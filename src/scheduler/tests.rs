use std::{
    sync::{
        Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use test_r::test;

use futures::executor::block_on;

use super::*;

// CI runners are slower and more contended than dev machines; REKESZ_TEST_TIMING_SCALE
// stretches the timing guards without weakening them locally.
fn scaled_budget(budget: Duration) -> Duration {
    let scale = std::env::var("REKESZ_TEST_TIMING_SCALE")
        .ok()
        .and_then(|value| value.parse::<f64>().ok())
        .unwrap_or(1.0)
        .max(1.0);
    budget.mul_f64(scale)
}

#[test]
fn maintenance_submission_after_final_empty_observation_gets_atomic_trailing_rerun() {
    let observed_empty = Arc::new((Mutex::new(false), Condvar::new()));
    let allow_completion = Arc::new((Mutex::new(false), Condvar::new()));
    let executions = Arc::new(AtomicUsize::new(0));
    let scheduler = MaintenanceScheduler::new(1, {
        let observed_empty = observed_empty.clone();
        let allow_completion = allow_completion.clone();
        let executions = executions.clone();
        Arc::new(move |_: &u8, _| {
            let run = executions.fetch_add(1, Ordering::AcqRel);
            if run == 0 {
                let (lock, wake) = &*observed_empty;
                *lock.lock().unwrap() = true;
                wake.notify_all();
                let (lock, wake) = &*allow_completion;
                let mut allowed = lock.lock().unwrap();
                while !*allowed {
                    allowed = wake.wait(allowed).unwrap();
                }
            }
            Ok(())
        })
    });
    assert!(scheduler.submit(7, 0));
    let (lock, wake) = &*observed_empty;
    let mut observed = lock.lock().unwrap();
    while !*observed {
        observed = wake.wait(observed).unwrap();
    }
    drop(observed);
    assert!(!scheduler.submit(7, 10));
    let (lock, wake) = &*allow_completion;
    *lock.lock().unwrap() = true;
    wake.notify_all();
    assert!(scheduler.wait_until_settled(scaled_budget(Duration::from_secs(2))));
    assert_eq!(executions.load(Ordering::Acquire), 2);
    assert_eq!(scheduler.stats().completed, 2);
}

type CancellationOrderHarness = (
    MaintenanceScheduler<u8>,
    Arc<(Mutex<bool>, Condvar)>,
    Arc<(Mutex<bool>, Condvar)>,
    Arc<AtomicUsize>,
);

fn cancellation_order_scheduler() -> CancellationOrderHarness {
    let entered = Arc::new((Mutex::new(false), Condvar::new()));
    let release = Arc::new((Mutex::new(false), Condvar::new()));
    let executions = Arc::new(AtomicUsize::new(0));
    let scheduler = MaintenanceScheduler::new(1, {
        let entered = entered.clone();
        let release = release.clone();
        let executions = executions.clone();
        Arc::new(move |_: &u8, _| {
            if executions.fetch_add(1, Ordering::AcqRel) == 0 {
                *entered.0.lock().unwrap() = true;
                entered.1.notify_all();
                let mut open = release.0.lock().unwrap();
                while !*open {
                    open = release.1.wait(open).unwrap();
                }
            }
            Ok(())
        })
    });
    (scheduler, entered, release, executions)
}

fn wait_bool(pair: &(Mutex<bool>, Condvar)) {
    let mut value = pair.0.lock().unwrap();
    while !*value {
        value = pair.1.wait(value).unwrap();
    }
}

#[test]
fn maintenance_submit_before_cancel_does_not_resurrect_cancelled_work() {
    let (scheduler, entered, release, executions) = cancellation_order_scheduler();
    assert!(scheduler.submit(1, 0));
    wait_bool(&entered);
    assert!(!scheduler.submit(1, 10));
    assert!(scheduler.cancel(&1));
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    assert!(scheduler.wait_until_settled(scaled_budget(Duration::from_secs(2))));
    assert_eq!(executions.load(Ordering::Acquire), 1);
    assert_eq!(scheduler.stats().cancelled, 1);
}

#[test]
fn maintenance_submit_after_cancel_gets_fresh_token_and_trailing_rerun() {
    let (scheduler, entered, release, executions) = cancellation_order_scheduler();
    assert!(scheduler.submit(1, 0));
    wait_bool(&entered);
    assert!(scheduler.cancel(&1));
    assert!(!scheduler.submit(1, 10));
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    assert!(scheduler.wait_until_settled(scaled_budget(Duration::from_secs(2))));
    assert_eq!(executions.load(Ordering::Acquire), 2);
    let stats = scheduler.stats();
    assert_eq!(stats.cancelled, 1);
    assert_eq!(stats.completed, 1);
}

#[test]
fn maintenance_cancel_all_blocks_trailing_resurrection() {
    let (scheduler, entered, release, executions) = cancellation_order_scheduler();
    assert!(scheduler.submit(1, 0));
    wait_bool(&entered);
    scheduler.cancel_all();
    assert!(!scheduler.submit(1, 10));
    *release.0.lock().unwrap() = true;
    release.1.notify_all();
    assert!(scheduler.wait_until_settled(scaled_budget(Duration::from_secs(2))));
    assert_eq!(executions.load(Ordering::Acquire), 1);
}

fn key(name: &str) -> JobKey {
    JobKey {
        path: PathBuf::from(name),
        variant: RenderVariant::Thumbnail { width: 300 },
        render_identity: RenderIdentity::default(),
        recipe: None,
    }
}

fn demand(key: JobKey, priority: JobPriority) -> JobDemand {
    JobDemand {
        key,
        priority,
        subscribe: true,
    }
}

fn error_result(name: &str) -> PreviewState {
    PreviewState::Error(name.to_string().into())
}

#[test]
fn interactive_work_overtakes_queued_visible_work() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let order = Arc::new(Mutex::new(Vec::new()));
    let (started_tx, started_rx) = mpsc::channel();
    let scheduler = RenderScheduler::new(1, {
        let gate = gate.clone();
        let order = order.clone();
        Arc::new(move |job, _, _| {
            order.lock().unwrap().push(job.path.clone());
            if job.path == std::path::Path::new("blocker") {
                started_tx.send(()).unwrap();
                let (lock, wake) = &*gate;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = wake.wait(released).unwrap();
                }
            }
            error_result("done")
        })
    });
    scheduler.replace_scope(
        DemandScopeId(1),
        vec![demand(key("blocker"), JobPriority::INTERACTIVE)],
    );
    started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    scheduler.replace_scope(
        DemandScopeId(2),
        vec![demand(key("visible"), JobPriority::visible(0))],
    );
    scheduler.replace_scope(
        DemandScopeId(3),
        vec![demand(key("interactive"), JobPriority::INTERACTIVE)],
    );
    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while scheduler.stats().completed < 3 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert_eq!(
        *order.lock().unwrap(),
        vec![
            key("blocker").path,
            key("interactive").path,
            key("visible").path
        ]
    );
}

#[test]
fn duplicate_demands_execute_once_and_notify_both_consumers() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let executions = Arc::new(AtomicUsize::new(0));
    let (started_tx, started_rx) = mpsc::channel();
    let scheduler = RenderScheduler::new(1, {
        let gate = gate.clone();
        let executions = executions.clone();
        Arc::new(move |_, _, _| {
            executions.fetch_add(1, Ordering::SeqCst);
            started_tx.send(()).unwrap();
            let (lock, wake) = &*gate;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = wake.wait(released).unwrap();
            }
            error_result("done")
        })
    });
    let first = scheduler
        .replace_scope(
            DemandScopeId(1),
            vec![demand(key("same"), JobPriority::visible(0))],
        )
        .pop()
        .unwrap();
    started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    let second = scheduler
        .replace_scope(
            DemandScopeId(2),
            vec![demand(key("same"), JobPriority::INTERACTIVE)],
        )
        .pop()
        .unwrap();
    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    assert!(matches!(
        block_on(first.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));
    assert!(matches!(
        block_on(second.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));
    assert_eq!(executions.load(Ordering::SeqCst), 1);
}

#[test]
fn clearing_a_scope_removes_queued_work() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let executed = Arc::new(Mutex::new(Vec::new()));
    let (started_tx, started_rx) = mpsc::channel();
    let scheduler = RenderScheduler::new(1, {
        let gate = gate.clone();
        let executed = executed.clone();
        Arc::new(move |job, _, _| {
            executed.lock().unwrap().push(job.path.clone());
            if job.path == std::path::Path::new("blocker") {
                started_tx.send(()).unwrap();
                let (lock, wake) = &*gate;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = wake.wait(released).unwrap();
                }
            }
            error_result("done")
        })
    });
    scheduler.replace_scope(
        DemandScopeId(1),
        vec![demand(key("blocker"), JobPriority::INTERACTIVE)],
    );
    started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    let obsolete = scheduler
        .replace_scope(
            DemandScopeId(2),
            vec![demand(key("obsolete"), JobPriority::visible(0))],
        )
        .pop()
        .unwrap();
    scheduler.clear_scope(DemandScopeId(2));
    assert!(matches!(
        block_on(obsolete.receiver).unwrap(),
        JobCompletion::Cancelled
    ));
    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while scheduler.stats().running > 0 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert!(!executed.lock().unwrap().contains(&key("obsolete").path));
}

#[test]
fn promoted_thumbnail_keeps_its_cache_subscription_during_scope_handoff() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (started_tx, started_rx) = mpsc::channel();
    let scheduler = RenderScheduler::new(1, {
        let gate = gate.clone();
        Arc::new(move |job, _, _| {
            if job.path == std::path::Path::new("blocker") {
                started_tx.send(()).unwrap();
                let (lock, wake) = &*gate;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = wake.wait(released).unwrap();
                }
            }
            error_result("done")
        })
    });
    scheduler.replace_scope(
        DemandScopeId(1),
        vec![demand(key("blocker"), JobPriority::INTERACTIVE)],
    );
    started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();

    let subscription = scheduler
        .replace_scope(
            DemandScopeId(2),
            vec![demand(key("thumbnail"), JobPriority::near_viewport(0))],
        )
        .pop()
        .unwrap();
    scheduler.replace_scope(
        DemandScopeId(3),
        vec![JobDemand {
            key: key("thumbnail"),
            priority: JobPriority::visible(0),
            subscribe: false,
        }],
    );
    scheduler.clear_scope(DemandScopeId(2));

    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    assert!(matches!(
        block_on(subscription.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));
}

#[test]
fn snapshot_exposes_running_and_dispatch_ordered_jobs() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (started_tx, started_rx) = mpsc::channel();
    let scheduler = RenderScheduler::new(1, {
        let gate = gate.clone();
        Arc::new(move |job, _, _| {
            if job.path == std::path::Path::new("running") {
                started_tx.send(()).unwrap();
                let (lock, wake) = &*gate;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = wake.wait(released).unwrap();
                }
            }
            error_result("done")
        })
    });
    scheduler.replace_scope(
        DemandScopeId(1),
        vec![demand(key("running"), JobPriority::INTERACTIVE)],
    );
    started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    scheduler.replace_scope(
        DemandScopeId(2),
        vec![
            demand(key("near"), JobPriority::near_viewport(0)),
            demand(key("visible-far"), JobPriority::visible(1)),
            demand(key("visible-near"), JobPriority::visible(10)),
        ],
    );

    let snapshot = scheduler.snapshot();
    assert_eq!(snapshot.running, 1);
    assert_eq!(snapshot.queued, 3);
    assert_eq!(snapshot.jobs[0].status, JobSnapshotStatus::Running);
    assert_eq!(snapshot.jobs[1].key.path, PathBuf::from("visible-near"));
    assert_eq!(snapshot.jobs[2].key.path, PathBuf::from("visible-far"));
    assert_eq!(snapshot.jobs[3].key.path, PathBuf::from("near"));
    assert_eq!(
        snapshot
            .jobs
            .iter()
            .filter(|job| job.priority.class >= PriorityClass::Visible && !job.cancelled)
            .count(),
        3
    );

    let (lock, wake) = &*gate;
    *lock.lock().unwrap() = true;
    wake.notify_all();
}

#[test]
fn foreground_demand_preempts_and_requeues_lower_running_work() {
    let executions = Arc::new(Mutex::new(Vec::new()));
    let background_runs = Arc::new(AtomicUsize::new(0));
    let (first_background_tx, first_background_rx) = mpsc::channel();
    let scheduler = RenderScheduler::new(1, {
        let executions = executions.clone();
        let background_runs = background_runs.clone();
        Arc::new(move |job, _, cancellation| {
            executions.lock().unwrap().push(job.path.clone());
            if job.path == std::path::Path::new("background")
                && background_runs.fetch_add(1, Ordering::SeqCst) == 0
            {
                first_background_tx.send(()).unwrap();
                while !cancellation.load(Ordering::Acquire) {
                    thread::yield_now();
                }
            }
            error_result("done")
        })
    });
    let background = scheduler
        .replace_scope(
            DemandScopeId(1),
            vec![demand(key("background"), JobPriority::near_viewport(0))],
        )
        .pop()
        .unwrap();
    first_background_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    let interactive = scheduler
        .replace_scope(
            DemandScopeId(2),
            vec![demand(key("interactive"), JobPriority::INTERACTIVE)],
        )
        .pop()
        .unwrap();

    assert!(matches!(
        block_on(interactive.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));
    assert!(matches!(
        block_on(background.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));
    assert_eq!(
        *executions.lock().unwrap(),
        vec![
            PathBuf::from("background"),
            PathBuf::from("interactive"),
            PathBuf::from("background")
        ]
    );
}

#[test]
fn configured_parallelism_is_a_hard_limit() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let scheduler = RenderScheduler::new(2, {
        let gate = gate.clone();
        let active = active.clone();
        let peak = peak.clone();
        Arc::new(move |_, _, _| {
            let now = active.fetch_add(1, Ordering::SeqCst) + 1;
            peak.fetch_max(now, Ordering::SeqCst);
            let (lock, wake) = &*gate;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = wake.wait(released).unwrap();
            }
            active.fetch_sub(1, Ordering::SeqCst);
            error_result("done")
        })
    });
    scheduler.replace_scope(
        DemandScopeId(1),
        (0..6)
            .map(|index| demand(key(&format!("job-{index}")), JobPriority::visible(0)))
            .collect(),
    );
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while active.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert_eq!(peak.load(Ordering::SeqCst), 2);
    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
}

#[test]
fn background_work_cannot_consume_the_reserved_interactive_slot() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (started_tx, started_rx) = mpsc::channel();
    let scheduler = RenderScheduler::new(2, {
        let gate = gate.clone();
        Arc::new(move |job, _, _| {
            started_tx.send(job.path.clone()).unwrap();
            if job.path != std::path::Path::new("interactive") {
                let (lock, wake) = &*gate;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = wake.wait(released).unwrap();
                }
            }
            error_result("done")
        })
    });
    scheduler.replace_scope(
        DemandScopeId(1),
        vec![
            demand(key("background-1"), JobPriority::speculative(0)),
            demand(key("background-2"), JobPriority::speculative(0)),
        ],
    );
    assert_eq!(
        started_rx
            .recv_timeout(scaled_budget(Duration::from_secs(2)))
            .unwrap(),
        PathBuf::from("background-1")
    );
    scheduler.replace_scope(
        DemandScopeId(2),
        vec![demand(key("interactive"), JobPriority::INTERACTIVE)],
    );
    assert_eq!(
        started_rx
            .recv_timeout(scaled_budget(Duration::from_secs(2)))
            .unwrap(),
        PathBuf::from("interactive")
    );
    let (lock, wake) = &*gate;
    *lock.lock().unwrap() = true;
    wake.notify_all();
}

#[test]
fn visible_render_demand_blocks_typed_maintenance_admission() {
    let render_gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (visible_started_tx, visible_started_rx) = mpsc::channel();
    let scheduler = RenderScheduler::new(1, {
        let render_gate = render_gate.clone();
        Arc::new(move |_, _, _| {
            visible_started_tx.send(()).unwrap();
            let (lock, wake) = &*render_gate;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = wake.wait(released).unwrap();
            }
            error_result("done")
        })
    });
    let maintenance_runs = Arc::new(AtomicUsize::new(0));
    let maintenance =
        MaintenanceScheduler::new_with_admission(1, scheduler.maintenance_admission(), {
            let maintenance_runs = maintenance_runs.clone();
            Arc::new(move |_: &u8, _| {
                maintenance_runs.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        });
    let visible = scheduler
        .replace_scope(
            DemandScopeId(9),
            vec![demand(key("visible"), JobPriority::visible(0))],
        )
        .pop()
        .unwrap();
    visible_started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    maintenance.submit(1, 0);
    thread::sleep(Duration::from_millis(30));
    assert_eq!(maintenance_runs.load(Ordering::SeqCst), 0);

    let (lock, wake) = &*render_gate;
    *lock.lock().unwrap() = true;
    wake.notify_all();
    assert!(matches!(
        block_on(visible.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while maintenance.stats().completed == 0 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert_eq!(maintenance_runs.load(Ordering::SeqCst), 1);
}

#[test]
fn all_planned_priority_classes_have_strict_ordering() {
    assert!(PriorityClass::Interactive > PriorityClass::Visible);
    assert!(PriorityClass::Visible > PriorityClass::NearViewport);
    assert!(PriorityClass::NearViewport > PriorityClass::Speculative);
}

#[test]
fn aging_eventually_promotes_old_speculative_work() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let order = Arc::new(Mutex::new(Vec::new()));
    let (started_tx, started_rx) = mpsc::channel();
    let scheduler = RenderScheduler::new_with_aging(1, Duration::from_millis(5), {
        let gate = gate.clone();
        let order = order.clone();
        Arc::new(move |job, _, _| {
            order.lock().unwrap().push(job.path.clone());
            if job.path == std::path::Path::new("blocker") {
                started_tx.send(()).unwrap();
                let (lock, wake) = &*gate;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = wake.wait(released).unwrap();
                }
            }
            error_result("done")
        })
    });
    scheduler.replace_scope(
        DemandScopeId(1),
        vec![demand(key("blocker"), JobPriority::INTERACTIVE)],
    );
    started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    // Give `old` a strictly lower rank than `new-background` so FIFO alone
    // cannot explain `old` running first — aging to `NearViewport` must happen.
    scheduler.replace_scope(
        DemandScopeId(2),
        vec![demand(key("old"), JobPriority::speculative(-10))],
    );
    thread::sleep(Duration::from_millis(12));
    scheduler.replace_scope(
        DemandScopeId(3),
        vec![demand(key("new-background"), JobPriority::speculative(0))],
    );
    scheduler.replace_scope(
        DemandScopeId(4),
        vec![demand(key("visible"), JobPriority::visible(0))],
    );
    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while scheduler.stats().completed < 4 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert_eq!(
        *order.lock().unwrap(),
        vec![
            key("blocker").path,
            key("visible").path,
            key("old").path,
            key("new-background").path,
        ]
    );
}

#[test]
fn disk_cache_probe_skips_unsubscribed_cached_job_but_executes_when_subscribed() {
    let executions = Arc::new(AtomicUsize::new(0));
    let exec_count = executions.clone();
    let scheduler = RenderScheduler::new_with_disk_cache_probe(
        1,
        Arc::new(move |_, _, _| {
            exec_count.fetch_add(1, Ordering::SeqCst);
            error_result("rendered")
        }),
        Arc::new(|job| job.path == std::path::Path::new("already-cached")),
    );

    // Unsubscribed disk-only prefetch for an already-cached key must skip executor.
    let subs = scheduler.replace_scope(
        DemandScopeId(1),
        vec![JobDemand {
            key: key("already-cached"),
            priority: JobPriority::speculative(0),
            subscribe: false,
        }],
    );
    assert!(subs.is_empty());
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while scheduler.stats().completed < 1 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert_eq!(scheduler.stats().completed, 1);
    assert_eq!(
        executions.load(Ordering::SeqCst),
        0,
        "unsubscribed already-cached job must not invoke decode/render executor"
    );

    // Subscribed demand for the same key must still run the executor so caller gets Pixels.
    let mut subs = scheduler.replace_scope(
        DemandScopeId(2),
        vec![demand(key("already-cached"), JobPriority::visible(0))],
    );
    let sub = subs.pop().unwrap();
    assert!(matches!(
        block_on(sub.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));
    assert_eq!(executions.load(Ordering::SeqCst), 1);
}

#[test]
fn foreground_subscriber_during_disk_cache_probe_promotes_executor_priority() {
    let probe_gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (probe_entered_tx, probe_entered_rx) = mpsc::channel();
    let seen_priority = Arc::new(Mutex::new(None));
    let exec_seen = seen_priority.clone();
    let probe_gate_worker = probe_gate.clone();

    let scheduler = RenderScheduler::new_with_disk_cache_probe(
        1,
        Arc::new(move |_, priority, _| {
            *exec_seen.lock().unwrap() = Some(priority);
            error_result("rendered")
        }),
        Arc::new(move |_| {
            let _ = probe_entered_tx.send(());
            let (lock, wake) = &*probe_gate_worker;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = wake.wait(released).unwrap();
            }
            true
        }),
    );

    // Start an unsubscribed speculative disk-only job; wait until it enters probe.
    scheduler.replace_scope(
        DemandScopeId(1),
        vec![JobDemand {
            key: key("promoted-mid-probe"),
            priority: JobPriority::speculative(0),
            subscribe: false,
        }],
    );
    probe_entered_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();

    // While probing, a foreground Visible scope subscribes to the exact same key.
    let mut subs = scheduler.replace_scope(
        DemandScopeId(2),
        vec![demand(key("promoted-mid-probe"), JobPriority::visible(0))],
    );
    let sub = subs.pop().unwrap();

    // Release the probe (returning `true`): scheduler must fall through to the
    // executor with the promoted `Visible` priority, not stale `Speculative`.
    {
        let (lock, wake) = &*probe_gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    assert!(matches!(
        block_on(sub.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));
    assert_eq!(
        *seen_priority.lock().unwrap(),
        Some(JobPriority::visible(0)),
        "executor must receive the promoted foreground priority after mid-probe subscription"
    );
}

#[test]
fn foreground_subscriber_during_disk_cache_probe_miss_promotes_executor_priority() {
    let probe_gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (probe_entered_tx, probe_entered_rx) = mpsc::channel();
    let seen_priority = Arc::new(Mutex::new(None));
    let exec_seen = seen_priority.clone();
    let probe_gate_worker = probe_gate.clone();

    let scheduler = RenderScheduler::new_with_disk_cache_probe(
        1,
        Arc::new(move |_, priority, _| {
            *exec_seen.lock().unwrap() = Some(priority);
            error_result("rendered")
        }),
        Arc::new(move |_| {
            let _ = probe_entered_tx.send(());
            let (lock, wake) = &*probe_gate_worker;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = wake.wait(released).unwrap();
            }
            false
        }),
    );

    scheduler.replace_scope(
        DemandScopeId(1),
        vec![JobDemand {
            key: key("promoted-mid-miss"),
            priority: JobPriority::speculative(0),
            subscribe: false,
        }],
    );
    probe_entered_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();

    let mut subs = scheduler.replace_scope(
        DemandScopeId(2),
        vec![demand(key("promoted-mid-miss"), JobPriority::visible(0))],
    );
    let sub = subs.pop().unwrap();

    {
        let (lock, wake) = &*probe_gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    assert!(matches!(
        block_on(sub.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));
    assert_eq!(
        *seen_priority.lock().unwrap(),
        Some(JobPriority::visible(0)),
        "executor must receive promoted foreground priority even when disk cache probe misses"
    );
}

#[test]
fn in_flight_speculative_job_wakes_broker_immediately_on_foreground_promotion() {
    // 2 CPU slots with 1 foreground reserve and a long grace timer (60s):
    // holding 1 slot means Speculative blocks until promoted to foreground.
    let broker = ResourceBroker::with_pool_config((2, 1), (1, 0), (1, 0), Duration::from_secs(60));
    let _held = broker
        .acquire(
            ResourceKind::Cpu,
            TaskPriority::UserBatch,
            &AtomicBool::new(false),
        )
        .unwrap();

    let exec_broker = broker.clone();
    let acquired_priority = Arc::new(Mutex::new(None));
    let exec_priority = acquired_priority.clone();
    let scheduler = RenderScheduler::new_with_promotion_and_probe(
        1,
        broker.clone(),
        Arc::new(move |_, _, promotion, cancelled| {
            if let Some((_permit, effective)) =
                exec_broker.acquire_promotable(ResourceKind::Cpu, promotion.clone(), cancelled)
            {
                *exec_priority.lock().unwrap() = Some(effective);
                error_result("done")
            } else {
                error_result("cancelled")
            }
        }),
        Arc::new(|_| false),
    );

    // Start a Speculative job; wait until it parks inside ResourceBroker::Cpu.
    let _bg_subs = scheduler.replace_scope(
        DemandScopeId(1),
        vec![demand(
            key("in-flight-promote"),
            JobPriority::speculative(0),
        )],
    );
    let wait_deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while broker.snapshot().cpu.waiters == 0 {
        assert!(
            Instant::now() < wait_deadline,
            "speculative job did not park on ResourceBroker::Cpu"
        );
        thread::yield_now();
    }

    // Promote the exact same in-flight job to Interactive: it must claim the
    // foreground reserve slot immediately instead of waiting for 60s grace.
    let started = Instant::now();
    let mut fg_subs = scheduler.replace_scope(
        DemandScopeId(2),
        vec![demand(key("in-flight-promote"), JobPriority::INTERACTIVE)],
    );
    let fg_sub = fg_subs.pop().unwrap();
    assert!(matches!(
        block_on(fg_sub.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));
    assert!(
        started.elapsed() < scaled_budget(Duration::from_secs(2)),
        "promoted in-flight render must claim foreground reserve immediately"
    );
    assert_eq!(
        *acquired_priority.lock().unwrap(),
        Some(TaskPriority::Interactive)
    );
}

#[test]
fn rapid_five_step_viewer_scroll_cancels_intermediates_and_completes_target() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (first_started_tx, first_started_rx) = mpsc::channel();
    let gate_worker = gate.clone();

    let scheduler = RenderScheduler::new(
        2,
        Arc::new(move |job, _, cancelled| {
            if job.path == std::path::Path::new("frame-0") {
                let _ = first_started_tx.send(());
            }
            if job.path != std::path::Path::new("frame-4") {
                let (lock, wake) = &*gate_worker;
                let mut released = lock.lock().unwrap();
                while !*released && !cancelled.load(Ordering::Acquire) {
                    released = wake
                        .wait_timeout(released, Duration::from_millis(5))
                        .unwrap()
                        .0;
                }
            }
            if cancelled.load(Ordering::Acquire) {
                return error_result("cancelled");
            }
            error_result("rendered")
        }),
    );

    let mut receivers = Vec::new();
    for step in 0..5 {
        let mut subs = scheduler.replace_scope(
            DemandScopeId(1),
            vec![demand(
                key(&format!("frame-{step}")),
                JobPriority::INTERACTIVE,
            )],
        );
        receivers.push(subs.pop().unwrap().receiver);
        if step == 0 {
            first_started_rx
                .recv_timeout(scaled_budget(Duration::from_secs(2)))
                .unwrap();
        }
    }

    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }

    for (idx, rx) in receivers.into_iter().enumerate() {
        let outcome = block_on(rx).unwrap();
        if idx < 4 {
            assert!(
                matches!(outcome, JobCompletion::Cancelled),
                "intermediate frame-{idx} must be cancelled by rapid scroll"
            );
        } else {
            assert!(
                matches!(outcome, JobCompletion::Finished(_)),
                "final target frame-4 must complete"
            );
        }
    }
}

#[test]
fn cancelled_running_generation_cannot_be_resurrected() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let executions = Arc::new(AtomicUsize::new(0));
    let (started_tx, started_rx) = mpsc::channel();
    let scheduler = RenderScheduler::new(1, {
        let gate = gate.clone();
        let executions = executions.clone();
        Arc::new(move |_, _, cancellation| {
            executions.fetch_add(1, Ordering::SeqCst);
            started_tx.send(()).unwrap();
            let (lock, wake) = &*gate;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = wake.wait(released).unwrap();
            }
            if cancellation.load(Ordering::Acquire) {
                error_result("cancelled")
            } else {
                error_result("done")
            }
        })
    });
    scheduler.replace_scope(
        DemandScopeId(1),
        vec![demand(key("same"), JobPriority::visible(0))],
    );
    started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    scheduler.clear_scope(DemandScopeId(1));
    let replacement = scheduler
        .replace_scope(
            DemandScopeId(2),
            vec![demand(key("same"), JobPriority::INTERACTIVE)],
        )
        .pop()
        .unwrap();
    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    assert!(matches!(
        block_on(replacement.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while scheduler.stats().running > 0 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert_eq!(executions.load(Ordering::SeqCst), 2);
}

#[test]
fn speculative_demand_has_no_foreground_subscription() {
    let scheduler = RenderScheduler::new(1, Arc::new(|_, _, _| error_result("done")));
    let subscriptions = scheduler.replace_scope(
        DemandScopeId(1),
        vec![JobDemand {
            key: key("background"),
            priority: JobPriority::speculative(0),
            subscribe: false,
        }],
    );
    assert!(subscriptions.is_empty());
    assert!(!scheduler.has_foreground_work());
}

fn loaded_result() -> PreviewState {
    let image = image::DynamicImage::ImageRgba8(image::ImageBuffer::from_pixel(
        1,
        1,
        image::Rgba([1, 2, 3, 255]),
    ));
    PreviewState::Loaded(Arc::new(crate::preview::DecodedPreview {
        image: Arc::new(crate::preview::decoded_image(&image)),
        metadata: crate::rendering::RenderMetadata {
            source_pipeline: crate::rendering::SourcePipeline::Standard,
            photographic: None,
            source_dimensions: (1, 1),
            output_dimensions: (1, 1),
            variant: RenderVariant::Thumbnail { width: 1 },
            orientation_applied: None,
            face_transform: None,
            develop: None,
        },
    }))
}

#[test]
fn multiple_foreground_demands_preempt_multiple_lower_running_jobs() {
    let (started_tx, started_rx) = mpsc::channel();
    let preempted = Arc::new(AtomicUsize::new(0));
    let scheduler = RenderScheduler::new(3, {
        let preempted = Arc::clone(&preempted);
        Arc::new(move |job, _, cancellation| {
            let name = job.path.to_string_lossy().to_string();
            if name.starts_with("bg-") {
                let _ = started_tx.send(name);
                while !cancellation.load(Ordering::Acquire) {
                    thread::yield_now();
                }
                preempted.fetch_add(1, Ordering::SeqCst);
            }
            error_result("done")
        })
    });
    // With parallelism = 3, worker 0 is foreground-only and workers 1 & 2 run
    // the two speculative background jobs.
    let _bg = scheduler.replace_scope(
        DemandScopeId(1),
        vec![
            demand(key("bg-1"), JobPriority::speculative(0)),
            demand(key("bg-2"), JobPriority::speculative(-1)),
        ],
    );
    for _ in 0..2 {
        started_rx
            .recv_timeout(scaled_budget(Duration::from_secs(2)))
            .unwrap();
    }
    // Submitting 3 Visible jobs needs 1 idle worker + BOTH running background
    // workers, so both background jobs must be preempted immediately.
    let visible = scheduler.replace_scope(
        DemandScopeId(2),
        vec![
            demand(key("vis-1"), JobPriority::visible(0)),
            demand(key("vis-2"), JobPriority::visible(-1)),
            demand(key("vis-3"), JobPriority::visible(-2)),
        ],
    );
    for subscription in visible {
        assert!(matches!(
            block_on(subscription.receiver).unwrap(),
            JobCompletion::Finished(_)
        ));
    }
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while preempted.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert_eq!(
        preempted.load(Ordering::SeqCst),
        2,
        "both running speculative jobs must be preempted when 3 foreground jobs arrive"
    );
}

#[test]
fn preempted_job_returning_loaded_delivers_to_pending_successor_without_redecoding() {
    let bg_executions = Arc::new(AtomicUsize::new(0));
    let (started_tx, started_rx) = mpsc::channel();
    let scheduler = RenderScheduler::new(1, {
        let bg_executions = Arc::clone(&bg_executions);
        Arc::new(move |job, _, cancellation| {
            if job.path == std::path::Path::new("background") {
                bg_executions.fetch_add(1, Ordering::SeqCst);
                let _ = started_tx.send(());
                while !cancellation.load(Ordering::Acquire) {
                    thread::yield_now();
                }
                // Simulate a late preemption where the decode already produced pixels.
                return loaded_result();
            }
            error_result("done")
        })
    });
    let bg_sub = scheduler
        .replace_scope(
            DemandScopeId(1),
            vec![demand(key("background"), JobPriority::near_viewport(0))],
        )
        .pop()
        .unwrap();
    started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    let fg_sub = scheduler
        .replace_scope(
            DemandScopeId(2),
            vec![demand(key("interactive"), JobPriority::INTERACTIVE)],
        )
        .pop()
        .unwrap();

    assert!(matches!(
        block_on(bg_sub.receiver).unwrap(),
        JobCompletion::Finished(PreviewState::Loaded(_))
    ));
    assert!(matches!(
        block_on(fg_sub.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));
    assert_eq!(
        bg_executions.load(Ordering::SeqCst),
        1,
        "completed Loaded preview from late preemption must satisfy the pending successor without re-decoding"
    );
}

#[test]
fn aged_speculative_job_never_outranks_fresh_near_viewport_overscan() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let order = Arc::new(Mutex::new(Vec::new()));
    let (started_tx, started_rx) = mpsc::channel();
    let scheduler = RenderScheduler::new_with_aging(1, Duration::from_millis(5), {
        let gate = gate.clone();
        let order = order.clone();
        Arc::new(move |job, _, _| {
            order.lock().unwrap().push(job.path.clone());
            if job.path == std::path::Path::new("blocker") {
                let _ = started_tx.send(());
                let (lock, wake) = &*gate;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = wake.wait(released).unwrap();
                }
            }
            error_result("done")
        })
    });
    scheduler.replace_scope(
        DemandScopeId(1),
        vec![demand(key("blocker"), JobPriority::INTERACTIVE)],
    );
    started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    scheduler.replace_scope(
        DemandScopeId(2),
        vec![demand(key("old-spec"), JobPriority::speculative(0))],
    );
    thread::sleep(Duration::from_millis(15));
    scheduler.replace_scope(
        DemandScopeId(3),
        vec![demand(
            key("fresh-overscan"),
            JobPriority::near_viewport(-5),
        )],
    );
    scheduler.replace_scope(
        DemandScopeId(4),
        vec![demand(key("fresh-spec"), JobPriority::speculative(0))],
    );
    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while scheduler.stats().completed < 4 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert_eq!(
        *order.lock().unwrap(),
        vec![
            key("blocker").path,
            key("fresh-overscan").path,
            key("old-spec").path,
            key("fresh-spec").path,
        ]
    );
}

#[test]
fn in_place_rank_promotion_on_running_job_does_not_spuriously_preempt_background() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (started_tx, started_rx) = mpsc::channel();
    let bg_cancelled = Arc::new(AtomicBool::new(false));
    let scheduler = RenderScheduler::new(2, {
        let gate = Arc::clone(&gate);
        let bg_cancelled = Arc::clone(&bg_cancelled);
        Arc::new(move |job, _, cancellation| {
            let _ = started_tx.send(job.path.clone());
            let (lock, wake) = &*gate;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = wake.wait(released).unwrap();
            }
            if job.path == std::path::Path::new("spec-b") && cancellation.load(Ordering::Acquire) {
                bg_cancelled.store(true, Ordering::Release);
            }
            error_result("done")
        })
    });
    // Submit the speculative job first so general Worker 1 claims it while
    // `foreground_only` Worker 0 stays free for `thumb-a`.
    let _bg = scheduler.replace_scope(
        DemandScopeId(2),
        vec![demand(key("spec-b"), JobPriority::speculative(0))],
    );
    started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    let _vis = scheduler.replace_scope(
        DemandScopeId(1),
        vec![demand(key("thumb-a"), JobPriority::visible(-10))],
    );
    started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    // Promoting an ALREADY RUNNING job in-place adds zero queued foreground
    // jobs and must NOT preempt the speculative worker on the other slot.
    scheduler.replace_scope(
        DemandScopeId(1),
        vec![JobDemand {
            key: key("thumb-a"),
            priority: JobPriority::visible(-2),
            subscribe: false,
        }],
    );
    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while scheduler.stats().completed < 2 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert!(
        !bg_cancelled.load(Ordering::Acquire),
        "in-place rank update on a running job must not spuriously preempt another worker"
    );
}

#[test]
fn consecutive_replace_scope_calls_do_not_double_count_cancelling_slots() {
    let (started_tx, started_rx) = mpsc::channel();
    let release_gate = Arc::new((Mutex::new(false), Condvar::new()));
    let preempted = Arc::new(AtomicUsize::new(0));
    let scheduler = RenderScheduler::new(3, {
        let release_gate = Arc::clone(&release_gate);
        let preempted = Arc::clone(&preempted);
        Arc::new(move |job, _, cancellation| {
            let name = job.path.to_string_lossy().to_string();
            let _ = started_tx.send(name.clone());
            if name == "vis-0" || name.starts_with("bg-") {
                let (lock, wake) = &*release_gate;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = wake.wait(released).unwrap();
                }
                if name.starts_with("bg-") && cancellation.load(Ordering::Acquire) {
                    preempted.fetch_add(1, Ordering::SeqCst);
                }
            }
            error_result("done")
        })
    });
    // Submit the two speculative jobs first so Workers 1 and 2 claim them
    // while `foreground_only` Worker 0 stays free for `vis-0`.
    let _s2 = scheduler.replace_scope(
        DemandScopeId(2),
        vec![
            demand(key("bg-1"), JobPriority::speculative(0)),
            demand(key("bg-2"), JobPriority::speculative(-1)),
        ],
    );
    for _ in 0..2 {
        started_rx
            .recv_timeout(scaled_budget(Duration::from_secs(2)))
            .unwrap();
    }
    let _s1 = scheduler.replace_scope(
        DemandScopeId(1),
        vec![demand(key("vis-0"), JobPriority::visible(0))],
    );
    started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    // Call 1 queues one Visible job -> preempts 1 background worker.
    let _s3 = scheduler.replace_scope(
        DemandScopeId(3),
        vec![demand(key("vis-1"), JobPriority::visible(1))],
    );
    // Call 2 arrives while the first preempted worker hasn't exited yet ->
    // 2 foreground jobs are queued, so the SECOND background worker must ALSO
    // be preempted.
    let _s4 = scheduler.replace_scope(
        DemandScopeId(4),
        vec![demand(key("inter-1"), JobPriority::INTERACTIVE)],
    );
    {
        let (lock, wake) = &*release_gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while preempted.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert_eq!(preempted.load(Ordering::SeqCst), 2);
}

#[test]
fn downgrading_preempted_visible_job_clears_foreground_demand_immediately() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (started_tx, started_rx) = mpsc::channel();
    let scheduler = RenderScheduler::new(1, {
        let gate = Arc::clone(&gate);
        Arc::new(move |job, _, _| {
            if job.path == std::path::Path::new("thumb") {
                let _ = started_tx.send(());
                let (lock, wake) = &*gate;
                let mut released = lock.lock().unwrap();
                while !*released {
                    released = wake.wait(released).unwrap();
                }
            }
            error_result("done")
        })
    });
    let _sub = scheduler.replace_scope(
        DemandScopeId(1),
        vec![demand(key("thumb"), JobPriority::visible(0))],
    );
    started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    // Interactive preempts the running Visible job, moving its demand to pending.
    let _inter = scheduler.replace_scope(
        DemandScopeId(2),
        vec![demand(key("active"), JobPriority::INTERACTIVE)],
    );
    // Clear Interactive and downgrade `thumb` to NearViewport while `thumb` is
    // still finishing its cancelled attempt.
    scheduler.clear_scope(DemandScopeId(2));
    scheduler.replace_scope(
        DemandScopeId(1),
        vec![JobDemand {
            key: key("thumb"),
            priority: JobPriority::near_viewport(0),
            subscribe: false,
        }],
    );
    assert!(
        !scheduler.has_foreground_work(),
        "downgraded preempted job must not leave stale foreground demand on cancelled running job"
    );
    assert!(
        !scheduler
            .maintenance_admission()
            .snapshot()
            .foreground_blocked
    );
    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
}

#[test]
fn dropping_scheduler_while_worker_finishes_does_not_reblock_maintenance_admission() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (started_tx, started_rx) = mpsc::channel();
    let (exited_tx, exited_rx) = mpsc::channel();
    let scheduler = RenderScheduler::new(1, {
        let gate = Arc::clone(&gate);
        Arc::new(move |_, _, _| {
            let _ = started_tx.send(());
            let (lock, wake) = &*gate;
            let mut released = lock.lock().unwrap();
            while !*released {
                released = wake.wait(released).unwrap();
            }
            let _ = exited_tx.send(());
            error_result("done")
        })
    });
    let admission = scheduler.maintenance_admission();
    scheduler.replace_scope(
        DemandScopeId(1),
        vec![
            demand(key("first"), JobPriority::INTERACTIVE),
            demand(key("second"), JobPriority::visible(0)),
        ],
    );
    started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    assert!(admission.snapshot().foreground_blocked);
    drop(scheduler);
    // Release the running worker after Drop: its cleanup must NOT re-block
    // `admission` due to the queued `second` job left in `state.jobs`.
    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    exited_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    thread::sleep(Duration::from_millis(20));
    assert!(
        !admission.snapshot().foreground_blocked,
        "worker exit during scheduler shutdown must never re-block MaintenanceAdmission"
    );
}

#[test]
fn add_to_scope_keeps_running_straggler_while_feeding_new_sliding_window_jobs() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (slow_started_tx, slow_started_rx) = mpsc::channel();
    let exec_gate = Arc::clone(&gate);
    // 3 workers: worker 0 is foreground-only, workers 1 & 2 serve Speculative jobs.
    let scheduler = RenderScheduler::new(
        3,
        Arc::new(move |job, _, cancelled| {
            if job.path.as_os_str() == "slow" {
                let _ = slow_started_tx.send(());
                let (lock, wake) = &*exec_gate;
                let mut open = lock.lock().unwrap();
                while !*open && !cancelled.load(Ordering::Acquire) {
                    let (next, _) = wake.wait_timeout(open, Duration::from_millis(10)).unwrap();
                    open = next;
                }
            }
            error_result("done")
        }),
    );

    let scope = DemandScopeId(14);
    let mut initial = scheduler.add_to_scope(
        scope,
        vec![
            demand(key("slow"), JobPriority::speculative(0)),
            demand(key("fast-1"), JobPriority::speculative(-1)),
        ],
    );
    let fast1_sub = initial.pop().unwrap();
    let slow_sub = initial.pop().unwrap();

    slow_started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();
    assert!(matches!(
        block_on(fast1_sub.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));

    // Refill the sliding window while `slow` is still running: `fast-2` must
    // execute on the free worker without cancelling or disturbing `slow`.
    let mut refill = scheduler.add_to_scope(
        scope,
        vec![demand(key("fast-2"), JobPriority::speculative(-2))],
    );
    let fast2_sub = refill.pop().unwrap();
    assert!(matches!(
        block_on(fast2_sub.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));

    // Release the straggler and confirm it still completes cleanly.
    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    assert!(matches!(
        block_on(slow_sub.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));
}

#[test]
fn add_to_scope_merges_duplicates_and_resets_stale_queued_promotion() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let (blocker_started_tx, blocker_started_rx) = mpsc::channel();
    let observed = Arc::new(Mutex::new(
        Vec::<(PathBuf, JobPriority, TaskPriority)>::new(),
    ));
    let exec_gate = Arc::clone(&gate);
    let exec_observed = Arc::clone(&observed);
    let scheduler = RenderScheduler::new_with_promotion_and_probe(
        1,
        ResourceBroker::new(1, 1, 1),
        Arc::new(move |job, priority, promotion, cancelled| {
            if job.path.as_os_str() == "blocker" {
                let _ = blocker_started_tx.send(());
                let (lock, wake) = &*exec_gate;
                let mut open = lock.lock().unwrap();
                while !*open && !cancelled.load(Ordering::Acquire) {
                    let (next, _) = wake.wait_timeout(open, Duration::from_millis(10)).unwrap();
                    open = next;
                }
            } else {
                exec_observed
                    .lock()
                    .unwrap()
                    .push((job.path.clone(), priority, promotion.get()));
            }
            error_result("done")
        }),
        Arc::new(|_| false),
    );

    // Occupy the single worker so subsequent jobs stay Queued.
    let _blocker = scheduler.replace_scope(
        DemandScopeId(1),
        vec![demand(key("blocker"), JobPriority::INTERACTIVE)],
    );
    blocker_started_rx
        .recv_timeout(scaled_budget(Duration::from_secs(2)))
        .unwrap();

    // 1. Duplicate keys in one `add_to_scope` call keep max priority, and a
    //    subsequent lower-priority `add_to_scope` on the same scope must NOT
    //    downgrade the queued job's priority.
    let scope_a = DemandScopeId(20);
    let subs_a1 = scheduler.add_to_scope(
        scope_a,
        vec![
            demand(key("merged"), JobPriority::visible(0)),
            demand(key("merged"), JobPriority::speculative(0)),
        ],
    );
    assert_eq!(subs_a1.len(), 1);
    let _subs_a2 = scheduler.add_to_scope(
        scope_a,
        vec![demand(key("merged"), JobPriority::speculative(0))],
    );

    // 2. A queued Speculative job temporarily gets a Visible demand from a
    //    foreground scope, which is then cleared BEFORE dispatch. When it
    //    finally starts as Speculative, its PromotionCell must NOT stay stuck
    //    at `TaskPriority::Visible`.
    let _spec_sub = scheduler.add_to_scope(
        DemandScopeId(21),
        vec![demand(key("demoted"), JobPriority::speculative(0))],
    );
    let _vis_sub = scheduler.replace_scope(
        DemandScopeId(22),
        vec![demand(key("demoted"), JobPriority::visible(0))],
    );
    scheduler.clear_scope(DemandScopeId(22));

    // Release the blocker so both queued jobs execute.
    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while observed.lock().unwrap().len() < 2 && Instant::now() < deadline {
        thread::yield_now();
    }

    let entries = observed.lock().unwrap().clone();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].0, PathBuf::from("merged"));
    assert_eq!(entries[0].1.class, PriorityClass::Visible);
    assert_eq!(entries[0].2, TaskPriority::Visible);
    assert_eq!(entries[1].0, PathBuf::from("demoted"));
    assert_eq!(entries[1].1.class, PriorityClass::Speculative);
    assert_eq!(
        entries[1].2,
        TaskPriority::Speculative,
        "stale queued promotion must not leak into PromotionCell after demotion"
    );
}

#[test]
fn set_parallelism_grows_and_shrinks_workers_live_without_dropping_inflight_jobs() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let exec_gate = Arc::clone(&gate);
    let exec_active = Arc::clone(&active);
    let exec_peak = Arc::clone(&peak);

    let scheduler = RenderScheduler::new(
        1,
        Arc::new(move |job, _, cancelled| {
            let now = exec_active.fetch_add(1, Ordering::SeqCst) + 1;
            exec_peak.fetch_max(now, Ordering::SeqCst);
            if job.path.as_os_str() != "after-shrink-spec" {
                let (lock, wake) = &*exec_gate;
                let mut open = lock.lock().unwrap();
                while !*open && !cancelled.load(Ordering::Acquire) {
                    let (next, _) = wake.wait_timeout(open, Duration::from_millis(10)).unwrap();
                    open = next;
                }
            }
            exec_active.fetch_sub(1, Ordering::SeqCst);
            error_result("done")
        }),
    );
    assert_eq!(scheduler.parallelism(), 1);

    let subs = scheduler.replace_scope(
        DemandScopeId(30),
        vec![
            demand(key("job-1"), JobPriority::visible(0)),
            demand(key("job-2"), JobPriority::visible(-1)),
            demand(key("job-3"), JobPriority::visible(-2)),
        ],
    );
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while active.load(Ordering::SeqCst) < 1 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert_eq!(active.load(Ordering::SeqCst), 1);

    // Growing live from 1 -> 4 immediately wakes new workers and runs all 3 concurrently.
    scheduler.set_parallelism(4);
    assert_eq!(scheduler.parallelism(), 4);
    let deadline = Instant::now() + scaled_budget(Duration::from_secs(2));
    while active.load(Ordering::SeqCst) < 3 && Instant::now() < deadline {
        thread::yield_now();
    }
    assert_eq!(active.load(Ordering::SeqCst), 3);
    assert_eq!(peak.load(Ordering::SeqCst), 3);

    // Shrinking live from 4 -> 1 while all 3 jobs are in flight must let all 3
    // complete cleanly (no cancellation) and allow worker 0 to resume serving
    // speculative jobs once back at 1 worker.
    scheduler.set_parallelism(1);
    assert_eq!(scheduler.parallelism(), 1);
    {
        let (lock, wake) = &*gate;
        *lock.lock().unwrap() = true;
        wake.notify_all();
    }
    for sub in subs {
        assert!(matches!(
            block_on(sub.receiver).unwrap(),
            JobCompletion::Finished(_)
        ));
    }

    let mut after = scheduler.replace_scope(
        DemandScopeId(31),
        vec![demand(
            key("after-shrink-spec"),
            JobPriority::speculative(0),
        )],
    );
    let after_sub = after.pop().unwrap();
    assert!(matches!(
        block_on(after_sub.receiver).unwrap(),
        JobCompletion::Finished(_)
    ));
}
