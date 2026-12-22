//! Active task registry for non-render, non-maintenance background tasks.
//!
//! Tasks such as directory scans, metadata enrichment, imports, map clustering,
//! album moves, and Lightroom catalog imports register a lightweight RAII
//! [`TaskGuard`] on [`super::ResourceBroker`] so the Activity drawer can display
//! all in-flight and queued work alongside render and maintenance queues.

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use super::TaskPriority;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrackedTaskKind {
    DirectoryScan,
    Metadata,
    RecursiveGrid,
    Import,
    AlbumMove,
    LightroomImport,
    MapClustering,
    StoryBuild,
    EnsureThumbnails,
    Develop,
}

impl TrackedTaskKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::DirectoryScan => "Folder scan",
            Self::Metadata => "Metadata",
            Self::RecursiveGrid => "Subfolder grid",
            Self::Import => "Import",
            Self::AlbumMove => "Album move",
            Self::LightroomImport => "Lightroom",
            Self::MapClustering => "Map",
            Self::StoryBuild => "Story build",
            Self::EnsureThumbnails => "Thumbnails",
            Self::Develop => "Develop",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TrackedTaskStatus {
    Queued,
    Running,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TrackedTaskSnapshot {
    pub id: u64,
    pub kind: TrackedTaskKind,
    pub label: Arc<str>,
    pub priority: TaskPriority,
    pub status: TrackedTaskStatus,
    pub cancellable: bool,
    pub cancelled: bool,
}

struct TrackedTaskEntry {
    kind: TrackedTaskKind,
    label: Arc<str>,
    priority: TaskPriority,
    status: TrackedTaskStatus,
    cancel: Option<Arc<AtomicBool>>,
}

#[derive(Default)]
pub(crate) struct TaskRegistry {
    next_id: AtomicU64,
    tasks: Mutex<HashMap<u64, TrackedTaskEntry>>,
}

impl TaskRegistry {
    pub(crate) fn track(
        self: &Arc<Self>,
        kind: TrackedTaskKind,
        label: impl Into<Arc<str>>,
        priority: TaskPriority,
        status: TrackedTaskStatus,
        cancel: Option<Arc<AtomicBool>>,
    ) -> TaskGuard {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
        let mut tasks = self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        tasks.insert(
            id,
            TrackedTaskEntry {
                kind,
                label: label.into(),
                priority,
                status,
                cancel,
            },
        );
        TaskGuard {
            registry: Arc::clone(self),
            id,
        }
    }

    pub(crate) fn snapshot(&self) -> Vec<TrackedTaskSnapshot> {
        let tasks = self
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut items: Vec<TrackedTaskSnapshot> = tasks
            .iter()
            .map(|(&id, entry)| TrackedTaskSnapshot {
                id,
                kind: entry.kind,
                label: Arc::clone(&entry.label),
                priority: entry.priority,
                status: entry.status,
                cancellable: entry.cancel.is_some(),
                cancelled: entry
                    .cancel
                    .as_ref()
                    .is_some_and(|flag| flag.load(Ordering::Acquire)),
            })
            .collect();
        items.sort_by(|left, right| {
            let left_running = left.status == TrackedTaskStatus::Running;
            let right_running = right.status == TrackedTaskStatus::Running;
            right_running
                .cmp(&left_running)
                .then_with(|| right.priority.cmp(&left.priority))
                .then_with(|| left.id.cmp(&right.id))
        });
        items
    }

    pub(crate) fn cancel(&self, id: u64) -> bool {
        let cancel = {
            let tasks = self
                .tasks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            tasks.get(&id).and_then(|entry| entry.cancel.clone())
        };
        if let Some(flag) = cancel {
            flag.store(true, Ordering::Release);
            true
        } else {
            false
        }
    }
}

/// RAII handle keeping a background task visible in the Activity drawer until
/// dropped.
pub struct TaskGuard {
    registry: Arc<TaskRegistry>,
    id: u64,
}

impl TaskGuard {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn set_status(&self, status: TrackedTaskStatus) {
        let mut tasks = self
            .registry
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = tasks.get_mut(&self.id) {
            entry.status = status;
        }
    }

    pub fn set_priority(&self, priority: TaskPriority) {
        let mut tasks = self
            .registry
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = tasks.get_mut(&self.id) {
            entry.priority = priority;
        }
    }

    pub fn set_label(&self, label: impl Into<Arc<str>>) {
        let mut tasks = self
            .registry
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(entry) = tasks.get_mut(&self.id) {
            entry.label = label.into();
        }
    }
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        let mut tasks = self
            .registry
            .tasks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        tasks.remove(&self.id);
    }
}
