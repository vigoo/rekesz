//! People workspace & rapid keyboard face-review triage pure state machines,
//! selection math, decision batching, and dialog validation.

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};

use crate::{catalog, rendering};

pub const PEOPLE_DECISION_CHUNK_SIZE: usize = 500;
pub const TRIAGE_PAGE_SIZE: usize = 500;
pub const TRIAGE_SWITCHER_LIMIT: usize = 200;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PeopleSwitcherEntry {
    pub person_id: i64,
    pub name: String,
    pub suggested: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriageQueueSource {
    Person,
    ReviewQueue,
}

/// Keyboard-first face-review work queue. Scope: one person's suggestions
/// (`person_id` set) or the whole review queue (`None`).
#[derive(Clone, Debug)]
pub struct PeopleTriageState {
    pub person_id: Option<i64>,
    pub person_name: Option<String>,
    pub source: TriageQueueSource,
    pub faces: Vec<catalog::people::FaceReviewItem>,
    pub cursor: usize,
    pub offset: u64,
    pub total: u64,
    pub context_mode: bool,
    pub decisions: HashMap<i64, PeopleDecision>,
    pub switcher: Vec<PeopleSwitcherEntry>,
    pub switcher_filter: String,
}

impl PeopleTriageState {
    pub fn current(&self) -> Option<&catalog::people::FaceReviewItem> {
        self.faces.get(self.cursor)
    }

    pub fn remaining(&self) -> usize {
        self.faces
            .iter()
            .skip(self.cursor)
            .filter(|face| !self.decisions.contains_key(&face.face_id))
            .count()
    }

    pub fn has_more_pages(&self) -> bool {
        self.offset + (self.faces.len() as u64) < self.total
    }

    pub fn scope_label(&self) -> String {
        match (&self.person_name, self.person_id) {
            (Some(name), _) => format!("for {name}"),
            _ => "in the review queue".to_owned(),
        }
    }

    pub fn empty_label(&self) -> String {
        match (&self.person_name, self.person_id) {
            (Some(name), _) => format!("No more suggestions for {name}."),
            _ => "No more suggestions in the review queue.".to_owned(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum PeopleDecision {
    Confirm,
    Reject,
    NotFace,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PeopleNameOperation {
    Rename { person_id: i64 },
    Create { face_ids: Vec<i64> },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PeopleTargetOperation {
    Merge {
        source_person_id: i64,
    },
    Move {
        source_person_id: i64,
        face_ids: Vec<i64>,
    },
    Assign {
        face_ids: Vec<i64>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PeopleOperationDialog {
    Name {
        operation: PeopleNameOperation,
        input: String,
    },
    Target {
        operation: PeopleTargetOperation,
        target_person_id: Option<i64>,
    },
    DeletePerson {
        person_id: i64,
        name: String,
    },
}

#[derive(Clone, Debug)]
pub enum PeopleMergePreviewLoad {
    Loading(i64),
    Loaded(Arc<catalog::people::MergePeoplePreview>),
    Error(i64, Arc<str>),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PeopleFaceKey {
    pub face_id: i64,
    pub person_id: i64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PeopleFaceSelection {
    pub selected: HashSet<PeopleFaceKey>,
    pub anchor: Option<PeopleFaceKey>,
    pub focus: Option<PeopleFaceKey>,
}

impl PeopleFaceSelection {
    pub fn click(
        &mut self,
        key: PeopleFaceKey,
        order: &[PeopleFaceKey],
        shift: bool,
        toggle: bool,
    ) {
        if shift {
            let anchor = self.anchor.unwrap_or(key);
            self.select_range(anchor, key, order, toggle);
        } else if toggle {
            if !self.selected.insert(key) {
                self.selected.remove(&key);
            }
            self.anchor = Some(key);
        } else {
            self.selected.clear();
            self.selected.insert(key);
            self.anchor = Some(key);
        }
        self.focus = Some(key);
    }

    pub fn move_focus(&mut self, order: &[PeopleFaceKey], delta: isize, extend: bool) {
        if order.is_empty() {
            return;
        }
        let current = self
            .focus
            .and_then(|key| order.iter().position(|candidate| *candidate == key))
            .unwrap_or(0);
        let next = current
            .saturating_add_signed(delta)
            .min(order.len().saturating_sub(1));
        let key = order[next];
        if extend {
            let anchor = self.anchor.unwrap_or(order[current]);
            self.select_range(anchor, key, order, false);
        } else {
            self.selected.clear();
            self.selected.insert(key);
            self.anchor = Some(key);
        }
        self.focus = Some(key);
    }

    pub fn select_all(&mut self, order: &[PeopleFaceKey]) {
        self.selected.extend(order.iter().copied());
        self.anchor = order.first().copied();
        self.focus = order.last().copied();
    }

    pub fn clear(&mut self) {
        self.selected.clear();
        self.anchor = None;
        self.focus = None;
    }

    fn select_range(
        &mut self,
        anchor: PeopleFaceKey,
        key: PeopleFaceKey,
        order: &[PeopleFaceKey],
        preserve: bool,
    ) {
        let Some(anchor_index) = order.iter().position(|candidate| *candidate == anchor) else {
            self.clear();
            self.selected.insert(key);
            self.anchor = Some(key);
            return;
        };
        let Some(key_index) = order.iter().position(|candidate| *candidate == key) else {
            return;
        };
        if !preserve {
            self.selected.clear();
        }
        let (start, end) = if anchor_index <= key_index {
            (anchor_index, key_index)
        } else {
            (key_index, anchor_index)
        };
        self.selected.extend(order[start..=end].iter().copied());
        self.anchor = Some(anchor);
    }
}

#[derive(Clone)]
pub enum PeoplePageLoad<T> {
    Loading,
    Loaded(T),
    Error(Arc<str>),
}

pub enum EitherPeoplePage {
    Overview(catalog::people::PersonPage),
    Faces(catalog::people::FaceReviewPage),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PeopleSpecialPage {
    Unnamed,
    Review,
    Ignored,
}

pub fn prepare_selected_face_ids(selection: &PeopleFaceSelection) -> Result<Vec<i64>, String> {
    let face_ids = selection
        .selected
        .iter()
        .map(|key| key.face_id)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    if face_ids.is_empty() {
        Err("Select at least one face first".to_owned())
    } else {
        Ok(face_ids)
    }
}

pub fn validate_people_operation_dialog(dialog: &PeopleOperationDialog) -> Result<(), String> {
    match dialog {
        PeopleOperationDialog::Name { input, .. } => {
            let count = input.trim().chars().count();
            if (1..=200).contains(&count) {
                Ok(())
            } else {
                Err("A person name must contain 1 to 200 characters".to_owned())
            }
        }
        PeopleOperationDialog::Target {
            operation,
            target_person_id,
        } => {
            let target = target_person_id.ok_or_else(|| "Choose a target person".to_owned())?;
            let source = match operation {
                PeopleTargetOperation::Merge { source_person_id }
                | PeopleTargetOperation::Move {
                    source_person_id, ..
                } => Some(*source_person_id),
                PeopleTargetOperation::Assign { .. } => None,
            };
            if source == Some(target) {
                Err("Source and target people must differ".to_owned())
            } else {
                Ok(())
            }
        }
        PeopleOperationDialog::DeletePerson { .. } => Ok(()),
    }
}

pub fn sanitize_people_name(input: &str) -> String {
    input
        .chars()
        .filter(|character| !character.is_control())
        .take(200)
        .collect()
}

pub fn people_merge_preview_text(preview: &catalog::people::MergePeoplePreview) -> String {
    let resulting_confirmed = preview
        .source_confirmed_faces
        .saturating_add(preview.target_confirmed_faces)
        .saturating_sub(preview.confirmation_deduplications);
    format!(
        "Result: {resulting_confirmed} confirmed faces. {} duplicate confirmations and {} duplicate assignments collapse; {} external catalog link(s) move. {}",
        preview.confirmation_deduplications,
        preview.assignment_deduplications,
        preview.external_links_moved,
        if preview.source_representative_will_be_discarded {
            "The target example face is kept and the source example is discarded."
        } else if preview.resulting_representative_face_id.is_some() {
            "The available example face is kept."
        } else {
            "No example face will be set."
        }
    )
}

pub fn validate_people_decision_batch(
    decisions: &[(i64, i64, PeopleDecision)],
) -> Result<(), String> {
    let mut confirmations = HashMap::new();
    for (face_id, person_id, decision) in decisions {
        if *decision != PeopleDecision::Confirm {
            continue;
        }
        if let Some(previous) = confirmations.insert(*face_id, *person_id)
            && previous != *person_id
        {
            return Err(format!(
                "Face {face_id} has multiple selected identities. Select only one person to accept."
            ));
        }
    }
    Ok(())
}

pub fn can_start_people_review_save(undo_pending: bool) -> bool {
    !undo_pending
}

pub fn can_start_people_undo(undo_pending: bool, pending_saves: usize) -> bool {
    !undo_pending && pending_saves == 0
}

pub fn coordinate_people_decision_chunks<T: Clone>(items: &[T]) -> Vec<Vec<T>> {
    items
        .chunks(PEOPLE_DECISION_CHUNK_SIZE)
        .map(<[T]>::to_vec)
        .collect()
}

pub fn people_decision_affects_row(
    decision: &(i64, i64, PeopleDecision),
    row_face_id: i64,
    row_person_id: i64,
) -> bool {
    decision.0 == row_face_id
        && (decision.2 == PeopleDecision::NotFace || decision.1 == row_person_id)
}

pub fn people_grid_column_count(available: f32, card_width: f32, gap: f32) -> usize {
    ((available + gap) / (card_width + gap)).floor().max(1.0) as usize
}

pub fn people_sort_label(sort: catalog::people::PeopleSort) -> &'static str {
    match sort {
        catalog::people::PeopleSort::Name => "Name",
        catalog::people::PeopleSort::Confirmed => "Confirmed",
        catalog::people::PeopleSort::Review => "Review",
        catalog::people::PeopleSort::RecentlyChanged => "Recent",
    }
}

pub fn next_people_sort(sort: catalog::people::PeopleSort) -> catalog::people::PeopleSort {
    match sort {
        catalog::people::PeopleSort::Name => catalog::people::PeopleSort::Confirmed,
        catalog::people::PeopleSort::Confirmed => catalog::people::PeopleSort::Review,
        catalog::people::PeopleSort::Review => catalog::people::PeopleSort::RecentlyChanged,
        catalog::people::PeopleSort::RecentlyChanged => catalog::people::PeopleSort::Name,
    }
}

pub fn people_representative_faces<'a>(
    people: &'a catalog::people::PeopleCatalog,
    person_id: i64,
    visible_face_ids: &HashSet<i64>,
) -> Vec<&'a catalog::people::FaceRecord> {
    let Some(person) = people.people.iter().find(|person| person.id == person_id) else {
        return Vec::new();
    };
    let confirmed = |face_id| {
        people.assignments.iter().any(|assignment| {
            assignment.person_id == person_id
                && assignment.face_id == face_id
                && assignment.kind == catalog::people::FaceAssignmentKind::Confirmed
        })
    };
    let preferred = person
        .representative_face_id
        .filter(|face_id| visible_face_ids.contains(face_id) && confirmed(*face_id))
        .and_then(|face_id| people.faces.iter().find(|face| face.id == face_id));
    let mut candidates = people
        .assignments
        .iter()
        .filter(|assignment| {
            assignment.person_id == person_id
                && assignment.kind == catalog::people::FaceAssignmentKind::Confirmed
                && visible_face_ids.contains(&assignment.face_id)
        })
        .filter_map(|assignment| {
            people
                .faces
                .iter()
                .find(|face| face.id == assignment.face_id)
                .map(|face| (assignment, face))
        })
        .filter(|(_, face)| {
            let area = (face.bounds[2] - face.bounds[0]) * (face.bounds[3] - face.bounds[1]);
            !face.ignored && area >= 0.0025
        })
        .collect::<Vec<_>>();
    candidates.sort_by(
        |(left_assignment, left_face), (right_assignment, right_face)| {
            let left_local = left_assignment.provenance == "rekesz";
            let right_local = right_assignment.provenance == "rekesz";
            right_local.cmp(&left_local).then_with(|| {
                let area = |face: &catalog::people::FaceRecord| {
                    (face.bounds[2] - face.bounds[0]) * (face.bounds[3] - face.bounds[1])
                };
                area(right_face).total_cmp(&area(left_face))
            })
        },
    );
    let mut faces = candidates
        .into_iter()
        .map(|(_, face)| face)
        .collect::<Vec<_>>();
    if let Some(preferred) = preferred
        && !preferred.ignored
        && let Some(index) = faces.iter().position(|face| face.id == preferred.id)
    {
        let preferred = faces.remove(index);
        faces.insert(0, preferred);
    }
    faces
}

pub fn face_overlay_bounds(
    metadata: &rendering::RenderMetadata,
    canonical_bounds: [f32; 4],
) -> [f32; 4] {
    metadata.face_transform.map_or_else(
        || {
            rendering::oriented_face_bounds(
                canonical_bounds,
                metadata.orientation_applied.unwrap_or(1),
            )
        },
        |transform| transform.bounds(canonical_bounds),
    )
}
