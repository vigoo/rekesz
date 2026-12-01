//! Album selections state, toolbar, overflow menu, context menu, and dialogs.

use super::*;

impl PictureBrowser {
    /// The album (directory) whose selections the grid toolbar is showing.
    pub(crate) fn selection_album(&self) -> PathBuf {
        // The person-filtered grid keys its selections under a virtual album
        // directory: below the library root so the selections storage's
        // relative-path encoding works, but never present on disk.
        if let Some(VirtualGrid::Person { person_id, .. }) = &self.person_grid {
            return self.settings.root.join(format!("@person-{person_id}"));
        }
        self.model.node(self.selected).path.to_path_buf()
    }

    pub(crate) fn album_selections(
        &self,
        directory: &Path,
    ) -> Vec<catalog::selections::AlbumSelection> {
        self.selections.get(directory).cloned().unwrap_or_default()
    }

    /// First free "Selection N" name for the album.
    pub(crate) fn auto_selection_name(&self, directory: &Path) -> String {
        let existing: HashSet<String> = self
            .album_selections(directory)
            .into_iter()
            .map(|selection| selection.name)
            .collect();
        for ordinal in 1.. {
            let name = format!("Selection {ordinal}");
            if !existing.contains(&name) {
                return name;
            }
        }
        unreachable!("ordinal loop always returns")
    }

    /// Trimmed and validated, or a precise error message for the dialog.
    pub(crate) fn validated_selection_name(
        &self,
        directory: &Path,
        raw: &str,
        ignore: Option<&str>,
    ) -> Result<String, String> {
        const NAME_MAX_CHARS: usize = 64;
        let name = raw.trim();
        if name.is_empty() {
            return Err("Enter a selection name.".to_owned());
        }
        if name.chars().count() > NAME_MAX_CHARS {
            return Err(format!(
                "Selection names are limited to {NAME_MAX_CHARS} characters."
            ));
        }
        if self
            .album_selections(directory)
            .iter()
            .any(|selection| Some(selection.name.as_str()) != ignore && selection.name == name)
        {
            return Err(format!("A selection named “{name}” already exists."));
        }
        Ok(name.to_owned())
    }

    pub(crate) fn replace_album_selections(
        &mut self,
        directory: PathBuf,
        selections: Vec<catalog::selections::AlbumSelection>,
        cx: &mut Context<Self>,
    ) {
        if !self.selections_loaded {
            self.settings_status = Some("Loading selections; try again shortly.".to_owned());
            cx.notify();
            return;
        }
        self.selections_save_retries.remove(&directory);
        if selections.is_empty() {
            self.selections.remove(&directory);
        } else {
            self.selections.insert(directory.clone(), selections);
        }
        self.selections_dirty.insert(directory);
        self.flush_selections_saves(cx);
        cx.notify();
    }

    /// Coalesced write pipeline: one per-directory snapshot-and-replace save
    /// at a time; edits during a save queue via `selections_dirty`.
    pub(crate) fn flush_selections_saves(&mut self, cx: &mut Context<Self>) {
        self.flush_selections_saves_excluding(None, cx)
    }

    /// `exclude` keeps a just-failed directory queued for its timed retry
    /// instead of being re-picked immediately (it sorts first in the dirty
    /// set, which would starve the other queued directories).
    pub(crate) fn flush_selections_saves_excluding(
        &mut self,
        exclude: Option<&Path>,
        cx: &mut Context<Self>,
    ) {
        if self.selections_save_in_flight {
            return;
        }
        // A save writes a directory's rows by path. While a move is pending
        // or running that path may be about to change; the queue waits, and
        // the move's completion (or the card closing) starts it again.
        if self.album_move.holds_catalog_writers() {
            return;
        }
        let Some(directory) = self
            .selections_dirty
            .iter()
            .find(|queued| Some(queued.as_path()) != exclude)
            .cloned()
        else {
            return;
        };
        self.selections_dirty.remove(&directory);
        self.selections_save_in_flight = true;
        let snapshot = self.selections.get(&directory).cloned().unwrap_or_default();
        let root = self.model.node(self.model.root()).path.to_path_buf();
        let directory_for_save = directory.clone();
        let admission = self.maintenance_admission.clone();
        let saving = cx.background_executor().spawn(async move {
            let _foreground = admission.begin_foreground_activity();
            catalog::selections::save_album_selections(&root, &directory_for_save, &snapshot)
        });
        cx.spawn(async move |this, cx| {
            let result = saving.await;
            this.update(cx, |this, cx| {
                this.selections_save_in_flight = false;
                match result {
                    Ok(()) => {
                        this.selections_save_retries.remove(&directory);
                        this.flush_selections_saves(cx);
                    }
                    Err(error) => {
                        // Keep the failed directory queued for a timed retry
                        // or the next edit; other queued directories keep
                        // saving meanwhile. After the budget is exhausted the
                        // directory is dropped until the next edit re-queues
                        // it, so a persistent failure cannot spin.
                        this.selections_dirty.insert(directory.clone());
                        let retries = this
                            .selections_save_retries
                            .get(&directory)
                            .copied()
                            .unwrap_or(0)
                            + 1;
                        this.selections_save_retries
                            .insert(directory.clone(), retries);
                        if retries <= SELECTIONS_SAVE_MAX_RETRIES {
                            let retry = cx.background_executor().timer(Duration::from_secs(2));
                            cx.spawn(async move |this, cx| {
                                retry.await;
                                this.update(cx, |this, cx| this.flush_selections_saves(cx))
                                    .ok();
                            })
                            .detach();
                        } else {
                            this.selections_dirty.remove(&directory);
                            this.settings_status =
                                Some(format!("Could not save selection changes: {error:#}"));
                        }
                        this.flush_selections_saves_excluding(Some(&directory), cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(crate) fn open_selection_dialog(
        &mut self,
        dialog: SelectionDialog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.selections_loaded {
            self.settings_status = Some("Loading selections; try again shortly.".to_owned());
            cx.notify();
            return;
        }
        self.selection_dialog_error = None;
        let input_entity = match &dialog {
            SelectionDialog::Create { input } | SelectionDialog::Rename { input, .. } => {
                Some(input.clone())
            }
            SelectionDialog::DeleteConfirm { .. } => None,
        };
        self.selection_dialog_subscription = input_entity.as_ref().map(|input| {
            cx.subscribe_in(
                input,
                window,
                move |this, input, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        let current = input.read(cx).value().to_string();
                        if current.contains('/') || current.contains('\\') {
                            let cleaned: String = current
                                .chars()
                                .filter(|ch| *ch != '/' && *ch != '\\')
                                .collect();
                            input.update(cx, |state, cx| state.set_value(cleaned, window, cx));
                            this.selection_dialog_error =
                                Some("Selection names cannot contain “/” or “\\”.".to_owned());
                        }
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => {
                        this.submit_selection_dialog(window, cx);
                    }
                    _ => {}
                },
            )
        });
        self.selection_dialog = Some(dialog);
        if let Some(input) = input_entity {
            input.read(cx).focus_handle(cx).focus(window, cx);
        } else {
            self.selection_dialog_focus.focus(window, cx);
        }
        cx.notify();
    }

    pub(crate) fn dismiss_selection_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selection_dialog = None;
        self.selection_dialog_subscription = None;
        self.selection_dialog_error = None;
        window.focus(&self.main_focus, cx);
        cx.notify();
    }

    pub(crate) fn submit_selection_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.selection_dialog.clone() else {
            return;
        };
        match dialog {
            SelectionDialog::Create { input } => {
                let raw = input.read(cx).value().to_string();
                let directory = self.selection_album();
                match self.validated_selection_name(&directory, &raw, None) {
                    Ok(name) => {
                        self.dismiss_selection_dialog(window, cx);
                        let mut selections = self.album_selections(&directory);
                        selections.push(catalog::selections::AlbumSelection {
                            name: name.clone(),
                            members: Vec::new(),
                            created_at: chrono_now_string(),
                        });
                        self.replace_album_selections(directory, selections, cx);
                        self.enter_editor_mode(name, cx);
                    }
                    Err(message) => {
                        self.selection_dialog_error = Some(message);
                        cx.notify();
                    }
                }
            }
            SelectionDialog::Rename {
                directory,
                name,
                input,
            } => {
                let raw = input.read(cx).value().to_string();
                match self.validated_selection_name(&directory, &raw, Some(&name)) {
                    Ok(new_name) => {
                        self.dismiss_selection_dialog(window, cx);
                        if new_name == name {
                            return;
                        }
                        // A mode targeting the renamed selection must follow the
                        // rename, or its rebuild lookup silently empties the grid.
                        let renamed_active = self.selection_album() == directory
                            && matches!(
                                &self.grid_selection_mode,
                                GridSelectionMode::Viewer { name: active }
                                    | GridSelectionMode::Editor { name: active }
                                        if *active == name
                            );
                        let mut selections = self.album_selections(&directory);
                        for selection in &mut selections {
                            if selection.name == name {
                                selection.name = new_name.clone();
                            }
                        }
                        self.replace_album_selections(directory, selections, cx);
                        if renamed_active {
                            match &mut self.grid_selection_mode {
                                GridSelectionMode::Viewer { name }
                                | GridSelectionMode::Editor { name } => *name = new_name,
                                _ => {}
                            }
                            self.rebuild_viewer_paths(cx);
                        }
                    }
                    Err(message) => {
                        self.selection_dialog_error = Some(message);
                        cx.notify();
                    }
                }
            }
            SelectionDialog::DeleteConfirm { directory, name } => {
                self.dismiss_selection_dialog(window, cx);
                if self.selection_album() == directory
                    && matches!(
                        &self.grid_selection_mode,
                        GridSelectionMode::Viewer { name: active }
                            | GridSelectionMode::Editor { name: active } if *active == name
                    )
                {
                    self.exit_grid_selection_mode(cx);
                }
                let selections = self
                    .album_selections(&directory)
                    .into_iter()
                    .filter(|selection| selection.name != name)
                    .collect();
                self.replace_album_selections(directory, selections, cx);
            }
        }
    }

    /// Key handling for the modal selection dialog: Escape dismisses, Enter
    /// submits; printable editing is handled by the focused `gpui-kit` `Input`.
    pub(crate) fn selection_dialog_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event.keystroke.key.as_str() {
            "escape" => {
                self.dismiss_selection_dialog(window, cx);
            }
            "enter" => {
                self.submit_selection_dialog(window, cx);
            }
            _ => {}
        }
    }

    pub(crate) fn viewer_selection_name(&self) -> Option<&str> {
        match &self.grid_selection_mode {
            GridSelectionMode::Viewer { name } => Some(name),
            _ => None,
        }
    }

    /// Distinct selection names across the merged listing whose per-leaf
    /// selection has at least one member that still exists in the merged
    /// listing, sorted.
    pub(crate) fn merged_union_names(&self) -> Vec<String> {
        let Some(RecursiveGridState {
            root,
            status: RecursiveGridStatus::Loaded(images),
            ..
        }) = &self.recursive_grid
        else {
            return Vec::new();
        };
        if *root != self.selected || self.selections.is_empty() {
            return Vec::new();
        }
        let live: HashSet<&PathBuf> = images.paths.iter().collect();
        let mut names = BTreeSet::new();
        for path in &images.paths {
            let Some(directory) = path.parent() else {
                continue;
            };
            if let Some(selections) = self.selections.get(directory) {
                for selection in selections {
                    if selection.members.iter().any(|member| live.contains(member)) {
                        names.insert(selection.name.as_str());
                    }
                }
            }
        }
        names.into_iter().map(str::to_owned).collect()
    }

    /// `(name, shown, total, folders)` for the merged union viewer banner:
    /// the union filter applied to the merged listing, and the number of
    /// distinct folders the shown images come from.
    pub(crate) fn merged_viewer_banner_state(&self) -> Option<(String, usize, usize, usize)> {
        let name = self.viewer_selection_name()?.to_owned();
        let shown = self.viewer_paths.as_ref().map(Vec::len).unwrap_or(0);
        let total = self.selected_images_merged_total()?;
        let folders = self
            .viewer_paths
            .as_ref()?
            .iter()
            .filter_map(|path| path.parent())
            .collect::<HashSet<_>>()
            .len();
        Some((name, shown, total, folders))
    }

    pub(crate) fn selected_images_merged_total(&self) -> Option<usize> {
        match &self.recursive_grid {
            Some(RecursiveGridState {
                root,
                status: RecursiveGridStatus::Loaded(images),
                ..
            }) if *root == self.selected => Some(images.paths.len()),
            _ => None,
        }
    }

    /// `(name, shown, total)` for the viewer banner: members present in the
    /// album's listing, out of the album's full listing.
    pub(crate) fn viewer_banner_state(&self) -> Option<(String, usize, usize)> {
        let name = self.viewer_selection_name()?.to_owned();
        let shown = self.viewer_paths.as_ref().map(Vec::len).unwrap_or(0);
        let total = self
            .model
            .loaded(self.selected)
            .map(|contents| contents.images.len())
            .unwrap_or(0);
        Some((name, shown, total))
    }

    pub(crate) fn active_editor_name(&self) -> Option<&str> {
        match &self.grid_selection_mode {
            GridSelectionMode::Editor { name } => Some(name),
            _ => None,
        }
    }

    pub(crate) fn editor_member_set(&self) -> Option<HashSet<PathBuf>> {
        let name = self.active_editor_name()?;
        let directory = self.selection_album();
        let selection = self
            .selections
            .get(&directory)?
            .iter()
            .find(|selection| selection.name == name)?;
        Some(selection.members.iter().cloned().collect())
    }

    /// `(name, marked, total)` for the editor banner: members that exist in
    /// the album's listing (dangling members are not counted), out of the
    /// album's full listing.
    pub(crate) fn editor_banner_state(&self) -> Option<(String, usize, usize)> {
        let name = self.active_editor_name()?.to_owned();
        let directory = self.selection_album();
        let listing: HashSet<&PathBuf> = self
            .model
            .loaded(self.selected)
            .map(|contents| contents.images.iter().collect())
            .unwrap_or_default();
        let selection = self
            .selections
            .get(&directory)?
            .iter()
            .find(|selection| selection.name == name)?;
        let marked = selection
            .members
            .iter()
            .filter(|member| listing.contains(member))
            .count();
        Some((name, marked, listing.len()))
    }

    /// Enters editor mode. Coming from viewer mode, the grid selection is
    /// remapped from the filtered index space back onto the full listing.
    pub(crate) fn enter_editor_mode(&mut self, name: String, cx: &mut Context<Self>) {
        let from = self.viewer_paths.take();
        self.grid_selection_mode = GridSelectionMode::Editor { name };
        if let Some(from) = from {
            let source = self
                .model
                .loaded(self.selected)
                .map(|contents| contents.images.clone())
                .unwrap_or_default();
            self.saved_selection =
                remap_image_selection_to_paths(&self.saved_selection, &from, &source);
            if let MainView::Dir(_, selection) = &mut self.main_view {
                *selection = remap_image_selection_to_paths(selection, &from, &source);
            }
        }
        self.reset_grid_prediction();
        cx.notify();
    }

    pub(crate) fn toggle_selection_membership(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let Some(name) = self.active_editor_name().map(str::to_owned) else {
            return;
        };
        let directory = self.selection_album();
        let mut selections = self.album_selections(&directory);
        let Some(selection) = selections
            .iter_mut()
            .find(|selection| selection.name == name)
        else {
            return;
        };
        if selection.members.contains(&path) {
            selection.members.retain(|member| *member != path);
        } else {
            selection.members.push(path);
        }
        self.replace_album_selections(directory, selections, cx);
        cx.notify();
    }

    /// The image a Space press would toggle: the focused grid tile while the
    /// editor is active on the grid.
    pub(crate) fn editor_focused_path(&self) -> Option<PathBuf> {
        if !matches!(self.main_view, MainView::Dir(..))
            || self.directory_view_mode != DirectoryViewMode::Grid
        {
            return None;
        }
        self.active_editor_name()?;
        let focused = match &self.main_view {
            MainView::Dir(_, selection) => selection.focused?,
            MainView::Image(_) => return None,
        };
        self.selected_images().get(focused).cloned()
    }

    pub(crate) fn enter_viewer_mode(&mut self, name: String, cx: &mut Context<Self>) {
        self.grid_selection_mode = GridSelectionMode::Viewer { name };
        self.rebuild_viewer_paths(cx);
        cx.notify();
    }

    /// Leaves viewer/editor mode. The listing's index space changes with the
    /// filter, so the grid selection is reset rather than remapped.
    pub(crate) fn exit_grid_selection_mode(&mut self, cx: &mut Context<Self>) {
        if self.grid_selection_mode == GridSelectionMode::Default {
            return;
        }
        self.grid_selection_mode = GridSelectionMode::Default;
        self.viewer_paths = None;
        self.saved_selection = ImageSelection::default();
        if let MainView::Dir(_, selection) = &mut self.main_view {
            *selection = ImageSelection::default();
        }
        self.reset_grid_prediction();
        cx.notify();
    }

    /// Recomputes the filtered viewer listing from the UNDERLYING source
    /// listing — never `selected_images()`, which returns `viewer_paths`
    /// itself in viewer mode and would re-filter the filtered list. Both the
    /// live grid selection and `saved_selection` are remapped onto the new
    /// index space by path.
    pub(crate) fn rebuild_viewer_paths(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.viewer_selection_name().map(str::to_owned) else {
            return;
        };
        let directory = self.selection_album();
        let merged = self.recursive_grid.is_some();
        let members: HashSet<PathBuf> = self
            .album_selections(&directory)
            .iter()
            .find(|selection| selection.name == name)
            .map(|selection| selection.members.iter().cloned().collect())
            .unwrap_or_default();
        // In merged mode the source must be read from the recursive listing
        // EXPLICITLY: `selected_images()` would return the OLD union's
        // `viewer_paths` here, and switching unions would show their
        // intersection instead of the target union.
        let source = if merged {
            match &self.recursive_grid {
                Some(RecursiveGridState {
                    root,
                    status: RecursiveGridStatus::Loaded(images),
                    ..
                }) if *root == self.selected => images.paths.clone(),
                _ => Vec::new(),
            }
        } else {
            self.model
                .loaded(self.selected)
                .map(|contents| contents.images.clone())
                .unwrap_or_default()
        };
        let from = self.viewer_paths.take().unwrap_or_else(|| source.clone());
        let per_directory = merged;
        let filtered: Vec<PathBuf> = source
            .iter()
            .filter(|path| {
                if per_directory {
                    // Union: check against the selection named `name` in the
                    // image's own directory, not one fixed album.
                    path.parent()
                        .and_then(|directory| self.selections.get(directory))
                        .and_then(|selections| {
                            selections.iter().find(|selection| selection.name == name)
                        })
                        .is_some_and(|selection| selection.members.contains(*path))
                } else {
                    members.contains(*path)
                }
            })
            .cloned()
            .collect();
        self.viewer_paths = Some(filtered.clone());
        self.saved_selection =
            remap_image_selection_to_paths(&self.saved_selection, &from, &filtered);
        if let MainView::Dir(_, selection) = &mut self.main_view {
            *selection = remap_image_selection_to_paths(selection, &from, &filtered);
        }
        self.reset_grid_prediction();
        cx.notify();
    }

    /// The toolbar group for persistent album selections: one swatch button
    /// per selection, the `+` (named) and `+ Quick` creation buttons, and the
    /// overflow entry beyond `SELECTIONS_TOOLBAR_LIMIT`. In the merged
    /// (recursive) view it renders the union names with viewer toggling only.
    pub(crate) fn render_selections_toolbar(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // In the merged (recursive) view the toolbar shows the union of the
        // same-named per-leaf selections across the merged listing, with
        // viewer toggling only: no creation, no overflow, no context menu.
        let merged = self.recursive_grid.is_some();
        let directory = self.selection_album();
        let album: Vec<catalog::selections::AlbumSelection> = if merged {
            self.merged_union_names()
                .into_iter()
                .map(|name| catalog::selections::AlbumSelection {
                    name,
                    members: Vec::new(),
                    created_at: String::new(),
                })
                .collect()
        } else {
            self.album_selections(&directory)
        };
        let overflow = album.len().saturating_sub(SELECTIONS_TOOLBAR_LIMIT);
        let visible = album.len().min(SELECTIONS_TOOLBAR_LIMIT);
        let group = div()
            .flex()
            .items_center()
            .mr_3()
            .rounded_sm()
            .bg(rgb(0x252932))
            .children((0..visible).map(|index| {
                let selection = &album[index];
                let directory = directory.clone();
                let name = selection.name.clone();
                let selector_name = selection.name.clone();
                let active = matches!(
                    &self.grid_selection_mode,
                    GridSelectionMode::Viewer { name: active } | GridSelectionMode::Editor { name: active }
                        if *active == selection.name
                );
                div()
                    .id(("album-selection", index))
                    .debug_selector(move || format!("#album-selection-{selector_name}"))
                    .tab_index(0)
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(rgb(if active { 0x36547a } else { 0x30343d }))
                    .hover(|this| this.bg(rgb(0x3b4658)))
                    .cursor_pointer()
                    .child(if active {
                        div()
                            .size(px(10.0))
                            .flex_shrink_0()
                            .rounded_xs()
                            .bg(rgb(0x9db8dd))
                    } else {
                        div()
                            .size(px(10.0))
                            .flex_shrink_0()
                            .rounded_xs()
                            .border_1()
                            .border_color(rgb(0x8d96a5))
                    })
                    .child(
                        div()
                            .max_w(px(120.0))
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .text_color(rgb(0xe1e5ec))
                            .child(selection.name.clone()),
                    )
                    .on_click({
                        let click_name = name.clone();
                        cx.listener(move |this, _, window, cx| {
                        let viewing_this = matches!(
                            &this.grid_selection_mode,
                            GridSelectionMode::Viewer { name: active } if *active == click_name
                        );
                        if viewing_this {
                            this.exit_grid_selection_mode(cx);
                        } else {
                            this.enter_viewer_mode(click_name.clone(), cx);
                        }
                        // The listing is keyboard-navigable after the click:
                        // hand focus back to the grid instead of leaving it
                        // on the toolbar swatch.
                        window.focus(&this.main_focus, cx);
                        })
                    })
                    .when(!merged, |this| {
                        this.on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                this.selection_context_menu = Some(SelectionContextMenu {
                                    directory: directory.clone(),
                                    name: name.clone(),
                                    position: (
                                        f32::from(event.position.x),
                                        f32::from(event.position.y),
                                    ),
                                });
                                this.selections_menu_open = false;
                                cx.stop_propagation();
                                cx.notify();
                            }),
                        )
                    })
            }))
            .when(overflow > 0, |this| {
                this.child(
                    div()
                        .id("more-selections")
                        .debug_selector(|| "#more-selections".to_owned())
                        .tab_index(0)
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(0x30343d))
                        .hover(|this| this.bg(rgb(0x3b4658)))
                        .cursor_pointer()
                        .text_sm()
                        .text_color(rgb(0xe1e5ec))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_, _, _, cx| cx.stop_propagation()),
                        )
                        .child(format!("{overflow} more"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.selections_menu_open = !this.selections_menu_open;
                            cx.notify();
                        })),
                )
            })
            .when(!merged, |this| {
                this.child(
                    div()
                        .id("add-selection")
                        .debug_selector(|| "#add-selection".to_owned())
                        .tab_index(0)
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(0x30343d))
                        .hover(|this| this.bg(rgb(0x3b4658)))
                        .cursor_pointer()
                        .text_sm()
                        .text_color(rgb(0xe1e5ec))
                        .child("+")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.selections_menu_open = false;
                            let input =
                                ui::new_input_state(window, cx, "Selection name", "", false);
                            this.open_selection_dialog(
                                SelectionDialog::Create { input },
                                window,
                                cx,
                            );
                        })),
                )
                .child(
                    div()
                        .id("quick-add-selection")
                        .debug_selector(|| "#quick-add-selection".to_owned())
                        .tab_index(0)
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .bg(rgb(0x30343d))
                        .hover(|this| this.bg(rgb(0x3b4658)))
                        .cursor_pointer()
                        .text_sm()
                        .text_color(rgb(0xe1e5ec))
                        .child("Quick +")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.selections_menu_open = false;
                            if !this.selections_loaded {
                                this.settings_status =
                                    Some("Loading selections; try again shortly.".to_owned());
                                cx.notify();
                                return;
                            }
                            let directory = this.selection_album();
                            let name = this.auto_selection_name(&directory);
                            let mut selections = this.album_selections(&directory);
                            selections.push(catalog::selections::AlbumSelection {
                                name: name.clone(),
                                members: Vec::new(),
                                created_at: chrono_now_string(),
                            });
                            this.replace_album_selections(directory, selections, cx);
                            this.enter_editor_mode(name.clone(), cx);
                            this.settings_status = Some(format!("Created selection “{name}”."));
                            cx.notify();
                        })),
                )
            });
        Some(group.into_any_element())
    }

    pub(crate) fn render_selection_context_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let Some(menu) = self.selection_context_menu.clone() else {
            self.selection_context_popup = None;
            return None;
        };
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        menu.directory.hash(&mut hasher);
        menu.name.hash(&mut hasher);
        menu.position.0.to_bits().hash(&mut hasher);
        menu.position.1.to_bits().hash(&mut hasher);
        let key = hasher.finish();

        let needs_build = self
            .selection_context_popup
            .as_ref()
            .is_none_or(|(cached_key, _, _)| *cached_key != key);
        if needs_build {
            let browser = cx.entity().downgrade();
            let popup = PopupMenu::build(window, cx, |popup, _window, _cx| {
                let b_edit = browser.clone();
                let b_rename = browser.clone();
                let b_delete = browser.clone();
                popup
                    .min_w(px(184.0))
                    .item(ui::popup_menu_item(
                        "selection-menu-edit",
                        "Edit",
                        false,
                        move |_, cx| {
                            let _ = b_edit.update(cx, |this, cx| {
                                if let Some(menu) = this.selection_context_menu.take() {
                                    this.selection_context_popup = None;
                                    this.enter_editor_mode(menu.name, cx);
                                }
                            });
                        },
                    ))
                    .item(ui::popup_menu_item(
                        "selection-menu-rename",
                        "Rename…",
                        false,
                        move |window, cx| {
                            let _ = b_rename.update(cx, |this, cx| {
                                if let Some(menu) = this.selection_context_menu.take() {
                                    this.selection_context_popup = None;
                                    let input = ui::new_input_state(
                                        window,
                                        cx,
                                        "Selection name",
                                        menu.name.clone(),
                                        true,
                                    );
                                    this.open_selection_dialog(
                                        SelectionDialog::Rename {
                                            directory: menu.directory,
                                            name: menu.name,
                                            input,
                                        },
                                        window,
                                        cx,
                                    );
                                }
                            });
                        },
                    ))
                    .separator()
                    .item(ui::popup_menu_item(
                        "selection-menu-delete",
                        "Delete…",
                        true,
                        move |window, cx| {
                            let _ = b_delete.update(cx, |this, cx| {
                                if let Some(menu) = this.selection_context_menu.take() {
                                    this.selection_context_popup = None;
                                    this.open_selection_dialog(
                                        SelectionDialog::DeleteConfirm {
                                            directory: menu.directory,
                                            name: menu.name,
                                        },
                                        window,
                                        cx,
                                    );
                                }
                            });
                        },
                    ))
            });
            let sub = cx.subscribe(&popup, |this, _, _: &DismissEvent, cx| {
                this.selection_context_menu = None;
                this.selection_context_popup = None;
                cx.notify();
            });
            self.selection_context_popup = Some((key, popup, sub));
        }

        let (_, popup, _) = self.selection_context_popup.as_ref()?;
        Some(
            deferred(
                anchored()
                    .position(point(px(menu.position.0), px(menu.position.1)))
                    .snap_to_window_with_margin(px(8.0))
                    .child(
                        div()
                            .id("selection-context-menu")
                            .debug_selector(|| "#selection-context-menu".to_owned())
                            .occlude()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_, _, _, cx| cx.stop_propagation()),
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(|_, _, _, cx| cx.stop_propagation()),
                            )
                            .child(popup.clone()),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// Overflow menu for albums with more selections than the toolbar shows.
    /// Lists the selections beyond the toolbar cap in a scrollable list with a
    /// visible scrollbar thumb.
    pub(crate) fn render_selections_overflow_menu(&self, cx: &mut Context<Self>) -> AnyElement {
        let merged = self.recursive_grid.is_some();
        let directory = self.selection_album();
        let count = if merged {
            self.merged_union_names()
                .len()
                .saturating_sub(SELECTIONS_TOOLBAR_LIMIT)
        } else {
            self.album_selections(&directory)
                .len()
                .saturating_sub(SELECTIONS_TOOLBAR_LIMIT)
        };
        let overflow = count;
        let list_height = px((count as f32 * 30.0).min(300.0));
        let title = if merged {
            format!("{overflow} more unions in this view")
        } else {
            format!("{overflow} more in this album")
        };
        div()
            .absolute()
            // Anchored below the header so it never covers the toolbar
            // button that toggles it (clicking the button again must close).
            .top(px(74.0))
            .right(px(8.0))
            .w(px(300.0))
            .rounded_md()
            .occlude()
            .bg(rgb(ui::DIALOG))
            .text_color(rgb(ui::TEXT))
            .border_1()
            .border_color(rgb(ui::DIALOG_BORDER))
            .shadow(ui::menu_shadow())
            .p_2()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.stop_propagation()),
            )
            .child(
                div()
                    .mb_2()
                    .text_sm()
                    .text_color(rgb(0xaeb4bf))
                    .child(title),
            )
            .child(
                div()
                    .relative()
                    .h(list_height)
                    .child(
                        uniform_list(
                            "selections-overflow-list",
                            count,
                            cx.processor(Self::render_selections_overflow_rows),
                        )
                        .size_full()
                        .track_scroll(&self.selections_menu_scroll)
                        .with_sizing_behavior(ListSizingBehavior::Auto),
                    )
                    .child(self.render_scrollbar(
                        "selections-menu-scrollbar",
                        &self.selections_menu_scroll,
                        cx,
                    )),
            )
            .into_any_element()
    }

    pub(crate) fn render_selections_overflow_rows(
        &mut self,
        rows: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let merged = self.recursive_grid.is_some();
        let directory = self.selection_album();
        let album: Vec<catalog::selections::AlbumSelection> = if merged {
            self.merged_union_names()
                .into_iter()
                .skip(SELECTIONS_TOOLBAR_LIMIT)
                .map(|name| catalog::selections::AlbumSelection {
                    name,
                    members: Vec::new(),
                    created_at: String::new(),
                })
                .collect()
        } else {
            self.album_selections(&directory)
                .into_iter()
                .skip(SELECTIONS_TOOLBAR_LIMIT)
                .collect()
        };
        rows.filter_map(|index| {
            let selection = album.get(index)?;
            let view_selector = selection.name.clone();
            let rename_directory = directory.clone();
            let rename_name = selection.name.clone();
            let delete_directory = directory.clone();
            let delete_name = selection.name.clone();
            let rename_selector = selection.name.clone();
            let delete_selector = selection.name.clone();
            let view_row = merged.then(|| {
                let name = selection.name.clone();
                div()
                    .id(("selection-overflow-view", index))
                    .debug_selector(move || format!("#selection-overflow-view-{view_selector}"))
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(rgb(0x30343d))
                    .hover(|this| this.bg(rgb(0x3b4658)))
                    .cursor_pointer()
                    .text_xs()
                    .child("View")
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            this.selections_menu_open = false;
                            this.enter_viewer_mode(name.clone(), cx);
                            cx.stop_propagation();
                        }),
                    )
            });
            Some(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .h(px(30.0))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_sm()
                            .child(selection.name.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .children(view_row)
                            .when(!merged, |this| {
                                this.child(
                                    div()
                                        .id(("selection-overflow-rename", index))
                                        .debug_selector(move || {
                                            format!("#selection-overflow-rename-{rename_selector}")
                                        })
                                        .px_2()
                                        .py_1()
                                        .rounded_sm()
                                        .bg(rgb(0x30343d))
                                        .hover(|this| this.bg(rgb(0x3b4658)))
                                        .cursor_pointer()
                                        .text_xs()
                                        .child("Rename")
                                        .on_mouse_down(
                                            MouseButton::Left,
                                            cx.listener(
                                                move |this, _: &MouseDownEvent, window, cx| {
                                                    this.selections_menu_open = false;
                                                    let input = ui::new_input_state(
                                                        window,
                                                        cx,
                                                        "Selection name",
                                                        rename_name.clone(),
                                                        true,
                                                    );
                                                    this.open_selection_dialog(
                                                        SelectionDialog::Rename {
                                                            directory: rename_directory.clone(),
                                                            name: rename_name.clone(),
                                                            input,
                                                        },
                                                        window,
                                                        cx,
                                                    );
                                                    cx.stop_propagation();
                                                },
                                            ),
                                        ),
                                )
                            })
                            .child(
                                div()
                                    .id(("selection-overflow-delete", index))
                                    .debug_selector(move || {
                                        format!("#selection-overflow-delete-{delete_selector}")
                                    })
                                    .ml_1()
                                    .px_2()
                                    .py_1()
                                    .rounded_sm()
                                    .bg(rgb(0x30343d))
                                    .hover(|this| this.bg(rgb(0x3b4658)))
                                    .cursor_pointer()
                                    .text_xs()
                                    .child("Delete")
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                            this.selections_menu_open = false;
                                            this.open_selection_dialog(
                                                SelectionDialog::DeleteConfirm {
                                                    directory: delete_directory.clone(),
                                                    name: delete_name.clone(),
                                                },
                                                window,
                                                cx,
                                            );
                                            cx.stop_propagation();
                                        }),
                                    ),
                            ),
                    )
                    .into_any_element(),
            )
        })
        .collect()
    }

    pub(crate) fn render_selection_dialog(
        &self,
        _window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(dialog) = self.selection_dialog.as_ref() else {
            return div().into_any_element();
        };
        let (title, hint, input, submit_label, submit_variant) = match dialog {
            SelectionDialog::Create { input } => (
                "Create selection",
                "Name the selection for this album.".to_owned(),
                Some(input),
                "Create",
                ui::ButtonVariant::Primary,
            ),
            SelectionDialog::Rename { name, input, .. } => (
                "Rename selection",
                format!("Enter a new name for “{name}”."),
                Some(input),
                "Rename",
                ui::ButtonVariant::Primary,
            ),
            SelectionDialog::DeleteConfirm { name, .. } => (
                "Delete selection",
                format!(
                    "Delete “{name}” from this album? Its member list is removed. This cannot be undone."
                ),
                None,
                "Delete",
                ui::ButtonVariant::Danger,
            ),
        };
        let panel = ui::dialog_card("selection-dialog-card", 480.0)
            .p_5()
            .gap_3()
            .child(ui::dialog_title(title))
            .child(ui::dialog_subtitle(hint))
            .when_some(input, |panel, input| {
                panel.child(ui::input_field("selection-name-input", input))
            })
            .when_some(self.selection_dialog_error.clone(), |panel, error| {
                panel.child(ui::inline_error(error))
            })
            .child(
                ui::dialog_footer()
                    .child(
                        ui::button(
                            "selection-dialog-cancel",
                            "Cancel",
                            ui::ButtonVariant::Default,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.dismiss_selection_dialog(window, cx);
                        })),
                    )
                    .child(
                        ui::button("selection-dialog-submit", submit_label, submit_variant)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_selection_dialog(window, cx);
                            })),
                    ),
            );
        ui::dialog_backdrop("selection-dialog-backdrop")
            .track_focus(&self.selection_dialog_focus)
            .on_action(cx.listener(|this, _: &InputEscape, window, cx| {
                this.dismiss_selection_dialog(window, cx);
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                if matches!(event.keystroke.key.as_str(), "escape" | "enter") {
                    this.selection_dialog_key_down(event, window, cx);
                    cx.stop_propagation();
                }
            }))
            .child(panel)
            .focus_trap("selection-dialog-trap", &self.selection_dialog_focus)
            .into_any_element()
    }
}
