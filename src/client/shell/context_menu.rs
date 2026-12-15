// Modified for Ring (https://github.com/nev-dru/ring), 2026. See the README for what changed.
use super::*;

impl ClientContextMenuOverlay {
    pub(super) fn items(&self) -> Vec<ClientContextMenuItem> {
        use ClientContextMenuAction as Action;

        let item = |label: &'static str, action| ClientContextMenuItem {
            label: label.into(),
            action,
            swatch: None,
        };
        let mut items = match &self.target {
            ClientContextMenuTarget::Workspace { is_git: false, .. } => {
                vec![item("Rename", Action::Rename), item("Close", Action::Close)]
            }
            ClientContextMenuTarget::Workspace {
                is_linked_worktree: false,
                has_worktree_children: false,
                ..
            } => vec![
                item("Rename", Action::Rename),
                item("Close", Action::Close),
                item("New worktree", Action::NewWorktree),
                item("Open worktree...", Action::OpenWorktree),
            ],
            ClientContextMenuTarget::Workspace {
                is_linked_worktree: true,
                ..
            } => vec![
                item("Rename", Action::Rename),
                item("Close", Action::Close),
                item("Delete worktree checkout...", Action::RemoveWorktree),
            ],
            ClientContextMenuTarget::Workspace {
                has_worktree_children: true,
                close_group,
                collapsed,
                ..
            } => vec![
                item("Rename", Action::Rename),
                item(
                    if *close_group { "Close group" } else { "Close" },
                    Action::Close,
                ),
                item("New worktree", Action::NewWorktree),
                item("Open worktree...", Action::OpenWorktree),
                item(
                    if *collapsed { "Expand" } else { "Collapse" },
                    Action::ToggleGroup,
                ),
            ],
            ClientContextMenuTarget::Tab { .. } => vec![
                item("New tab", Action::NewTab),
                item("Rename", Action::Rename),
                item("Close", Action::Close),
            ],
            ClientContextMenuTarget::Pane {
                source_pane_id,
                has_manual_label,
                right_click_passthrough,
                ..
            } => {
                let mut items = vec![item("Rename pane", Action::RenamePane)];
                if *has_manual_label {
                    items.push(item("Clear pane name", Action::ClearPaneName));
                }
                if source_pane_id.is_some() {
                    items.push(item("Swap with focused pane", Action::SwapWithFocusedPane));
                }
                items.extend([
                    item("Split right", Action::SplitRight),
                    item("Split down", Action::SplitDown),
                    item("Zoom", Action::Zoom),
                    item(
                        if *right_click_passthrough {
                            "Use Herdr right-click menu"
                        } else {
                            "Send right-clicks to pane"
                        },
                        Action::ToggleRightClickPassthrough,
                    ),
                    item("Close pane", Action::ClosePane),
                ]);
                items
            }
            ClientContextMenuTarget::Agent => Vec::new(),
            ClientContextMenuTarget::RingHeader => {
                vec![item("Edit group...", Action::RingEditGroup)]
            }
            ClientContextMenuTarget::RingTagColours => {
                let current = self
                    .ring
                    .as_ref()
                    .and_then(|ring| ring.tags.get(ring.picking?)?.1);
                return (0..ring_tags::COLOURS)
                    .map(|colour| ClientContextMenuItem {
                        label: format!(
                            "{}■ {}",
                            if current == Some(colour) {
                                "✓ "
                            } else {
                                "  "
                            },
                            ring_tags::colour_name(colour)
                        )
                        .into(),
                        action: Action::RingPickColour(colour),
                        swatch: Some(colour),
                    })
                    .collect();
            }
        };
        if let Some(ring) = self.ring.as_ref().filter(|ring| ring.row.is_some()) {
            items.extend(ring.groups.iter().enumerate().map(|(index, group)| {
                ClientContextMenuItem {
                    label: if group.id == ring.current {
                        format!("✓ In {}", group.label)
                    } else {
                        format!("Move to {}", group.label)
                    }
                    .into(),
                    action: Action::RingMoveToGroup(index),
                    swatch: None,
                }
            }));
            items.push(item("New group...", Action::RingNewGroup));
            if ring.current != ring_groups::GroupId::Ungrouped {
                items.push(item("Remove from group", Action::RingUngroup));
            }
            items.push(item("Tags...", Action::RingEditTags));
            items.extend(ring.tags.iter().enumerate().map(|(index, (name, _))| {
                ClientContextMenuItem {
                    label: format!("Colour of {name}...").into(),
                    action: Action::RingTagColour(index),
                    swatch: None,
                }
            }));
        }
        items
    }
}

impl ClientShellState {
    pub(super) fn open_workspace_context_menu(&mut self, workspace_id: String, x: u16, y: u16) {
        let Some(snapshot) = self.snapshot.as_deref() else {
            return;
        };
        let Some(workspace) = snapshot
            .workspaces
            .iter()
            .find(|workspace| workspace.workspace_id == workspace_id)
        else {
            return;
        };
        let worktree = workspace.worktree.as_ref();
        let has_worktree_children = worktree.is_some_and(|worktree| {
            !worktree.is_linked_worktree
                && snapshot.workspaces.iter().any(|candidate| {
                    candidate.worktree.as_ref().is_some_and(|candidate| {
                        candidate.key == worktree.key && candidate.is_linked_worktree
                    })
                })
        });
        // A linked worktree child follows its parent's group, so it gets no group items.
        let ring = (!worktree.is_some_and(|worktree| worktree.is_linked_worktree))
            .then(|| {
                self.ring_menu(
                    ring_groups::Panel::Spaces,
                    Some(ring_groups::Target::Workspace(workspace_id.clone())),
                    ring_groups::group_id(ring_groups::token(
                        &workspace.tokens,
                        ring_groups::TOKEN_GROUP,
                    )),
                )
            })
            .flatten();
        let close_group = super::sidebar::workspace_close_is_group(snapshot, workspace);
        let collapsed = worktree.is_some_and(|worktree| {
            self.group_is_collapsed(&self.active_endpoint_id, &worktree.key)
        });
        self.overlay = Some(ClientShellOverlay::ContextMenu(ClientContextMenuOverlay {
            target: ClientContextMenuTarget::Workspace {
                workspace_id,
                is_git: worktree.is_some() || workspace.branch.is_some(),
                is_linked_worktree: worktree.is_some_and(|worktree| worktree.is_linked_worktree),
                has_worktree_children,
                close_group,
                collapsed,
            },
            x,
            y,
            highlighted: 0,
            scroll: 0,
            ring,
        }));
    }

    pub(super) fn open_tab_context_menu(&mut self, tab_id: String, x: u16, y: u16) {
        let Some(tab) = self
            .snapshot
            .as_deref()
            .and_then(|snapshot| snapshot.tabs.iter().find(|tab| tab.tab_id == tab_id))
        else {
            return;
        };
        self.overlay = Some(ClientShellOverlay::ContextMenu(ClientContextMenuOverlay {
            target: ClientContextMenuTarget::Tab {
                tab_id,
                workspace_id: tab.workspace_id.clone(),
            },
            x,
            y,
            highlighted: 0,
            scroll: 0,
            ring: None,
        }));
    }

    pub(super) fn open_pane_context_menu(&mut self, pane_id: String, x: u16, y: u16) {
        let Some(snapshot) = self.snapshot.as_deref() else {
            return;
        };
        let Some(pane) = snapshot.panes.iter().find(|pane| pane.pane_id == pane_id) else {
            return;
        };
        let source_pane_id = snapshot
            .focused_pane_id
            .clone()
            .filter(|focused| focused != &pane_id);
        self.overlay = Some(ClientShellOverlay::ContextMenu(ClientContextMenuOverlay {
            target: ClientContextMenuTarget::Pane {
                pane_id,
                workspace_id: pane.workspace_id.clone(),
                source_pane_id,
                has_manual_label: pane.label.is_some(),
                right_click_passthrough: pane.right_click_passthrough,
            },
            x,
            y,
            highlighted: 0,
            scroll: 0,
            ring: None,
        }));
    }

    pub(super) fn move_context_menu_selection(&mut self, delta: isize) {
        let visible = self.hits.context_menu_rows.len().max(1);
        let Some(ClientShellOverlay::ContextMenu(menu)) = self.overlay.as_mut() else {
            return;
        };
        let item_count = menu.items().len();
        if item_count == 0 {
            return;
        }
        menu.highlighted = (menu.highlighted as isize + delta)
            .clamp(0, item_count.saturating_sub(1) as isize) as usize;
        // Keep the highlighted item among the rows the last frame had room for.
        if menu.highlighted < menu.scroll {
            menu.scroll = menu.highlighted;
        } else if menu.highlighted >= menu.scroll + visible {
            menu.scroll = menu.highlighted + 1 - visible;
        }
    }

    /// Ring's keyboard toggle. With `all` false it collapses or expands the groups holding the
    /// focused space and the focused agent. With `all` true it expands every group when any is
    /// collapsed, and collapses them all otherwise. Works without the mouse.
    pub(super) fn ring_toggle_groups(&mut self, all: bool, outcome: &mut ClientShellInput) {
        if !self.ring_active() {
            return;
        }
        let Some(snapshot) = self.snapshot.as_deref() else {
            return;
        };
        let focused_space = snapshot.workspaces.iter().find(|space| space.focused);
        let focused_agent = snapshot.agents.iter().find(|agent| agent.focused);
        let mut keys = Vec::new();
        for panel in [ring_groups::Panel::Spaces, ring_groups::Panel::Agents] {
            let groups = self.ring_group_infos(panel);
            if groups.is_empty() {
                continue; // no named groups: this panel shows no headers
            }
            if all {
                keys.extend(
                    groups
                        .iter()
                        .map(|group| ring_groups::collapse_key(panel, &group.id)),
                );
                keys.push(ring_groups::collapse_key(
                    panel,
                    &ring_groups::GroupId::Ungrouped,
                ));
                continue;
            }
            let tokens = match panel {
                ring_groups::Panel::Spaces => focused_space.map(|space| space.tokens.as_slice()),
                ring_groups::Panel::Agents => focused_agent.map(|agent| agent.tokens.as_slice()),
            };
            if let Some(tokens) = tokens {
                let id =
                    ring_groups::group_id(ring_groups::token(tokens, ring_groups::TOKEN_GROUP));
                keys.push(ring_groups::collapse_key(panel, &id));
            }
        }
        if keys.is_empty() {
            return;
        }
        let any_collapsed = keys.iter().any(|key| self.collapsed_groups.contains(key));
        if all {
            if any_collapsed {
                self.collapsed_groups
                    .retain(|key| !key.starts_with("ring:") && !key.starts_with("ring-agents:"));
            } else {
                self.collapsed_groups.extend(keys);
            }
        } else {
            for key in keys {
                if !self.collapsed_groups.remove(&key) {
                    self.collapsed_groups.insert(key);
                }
            }
        }
        outcome.repaint = true;
        self.persist_chrome_preferences(outcome);
    }

    /// The Ring groups of a panel, with their members, in display order.
    fn ring_group_infos(&self, panel: ring_groups::Panel) -> Vec<RingGroupInfo> {
        let Some(snapshot) = self.snapshot.as_deref() else {
            return Vec::new();
        };
        let (layout, members): (_, Vec<ring_groups::Target>) = match panel {
            ring_groups::Panel::Spaces => {
                let entries = render::workspace_entries(snapshot, &self.collapsed_groups);
                (
                    render::ring_space_display(snapshot, &self.collapsed_groups).layout,
                    entries
                        .iter()
                        .map(|entry| {
                            ring_groups::Target::Workspace(
                                snapshot.workspaces[entry.index].workspace_id.clone(),
                            )
                        })
                        .collect(),
                )
            }
            ring_groups::Panel::Agents => {
                let (layout, agents) = super::agent_sidebar::ring_agent_layout(
                    snapshot,
                    self.config.agent_panel_sort,
                    &self.collapsed_groups,
                );
                (
                    layout,
                    agents
                        .iter()
                        .map(|agent| ring_groups::Target::Pane(agent.pane_id.clone()))
                        .collect(),
                )
            }
        };
        layout
            .sections
            .into_iter()
            .filter(|section| section.id != ring_groups::GroupId::Ungrouped)
            .map(|section| RingGroupInfo {
                id: section.id,
                label: section.label,
                note: section.note,
                members: section
                    .members
                    .iter()
                    .map(|member| members[*member].clone())
                    .collect(),
            })
            .collect()
    }

    /// Ring's group items for a menu. `None` with a second machine connected, where the sidebar
    /// shows no groups.
    fn ring_menu(
        &self,
        panel: ring_groups::Panel,
        row: Option<ring_groups::Target>,
        current: ring_groups::GroupId,
    ) -> Option<RingMenu> {
        let tags = row
            .as_ref()
            .and_then(|row| {
                let snapshot = self.snapshot.as_deref()?;
                let tokens = match row {
                    ring_groups::Target::Workspace(id) => {
                        &snapshot
                            .workspaces
                            .iter()
                            .find(|workspace| &workspace.workspace_id == id)?
                            .tokens
                    }
                    ring_groups::Target::Pane(id) => {
                        &snapshot
                            .agents
                            .iter()
                            .find(|agent| &agent.pane_id == id)?
                            .tokens
                    }
                };
                Some(ring_tags::of(tokens))
            })
            .unwrap_or_default();
        self.ring_active().then(|| RingMenu {
            panel,
            row,
            current,
            groups: self.ring_group_infos(panel),
            tags,
            picking: None,
        })
    }

    pub(super) fn open_agent_context_menu(&mut self, pane_id: String, x: u16, y: u16) {
        let Some(current) = self.snapshot.as_deref().and_then(|snapshot| {
            snapshot
                .agents
                .iter()
                .find(|agent| agent.pane_id == pane_id)
                .map(|agent| {
                    ring_groups::group_id(ring_groups::token(
                        &agent.tokens,
                        ring_groups::TOKEN_GROUP,
                    ))
                })
        }) else {
            return;
        };
        let Some(ring) = self.ring_menu(
            ring_groups::Panel::Agents,
            Some(ring_groups::Target::Pane(pane_id)),
            current,
        ) else {
            return;
        };
        self.overlay = Some(ClientShellOverlay::ContextMenu(ClientContextMenuOverlay {
            target: ClientContextMenuTarget::Agent,
            x,
            y,
            highlighted: 0,
            scroll: 0,
            ring: Some(ring),
        }));
    }

    /// The menu of a named group header: edit its name and description.
    pub(super) fn open_ring_header_menu(
        &mut self,
        panel: ring_groups::Panel,
        id: ring_groups::GroupId,
        x: u16,
        y: u16,
    ) {
        if id == ring_groups::GroupId::Ungrouped {
            return;
        }
        let Some(ring) = self.ring_menu(panel, None, id) else {
            return;
        };
        self.overlay = Some(ClientShellOverlay::ContextMenu(ClientContextMenuOverlay {
            target: ClientContextMenuTarget::RingHeader,
            x,
            y,
            highlighted: 0,
            scroll: 0,
            ring: Some(ring),
        }));
    }

    fn activate_ring_context_action(
        &mut self,
        ring: Option<RingMenu>,
        at: (u16, u16),
        action: ClientContextMenuAction,
        outcome: &mut ClientShellInput,
    ) {
        const EDITOR_TITLE: &str = "group: name | description";
        let Some(ring) = ring else {
            return;
        };
        match (action, ring.row) {
            (ClientContextMenuAction::RingMoveToGroup(index), Some(row)) => {
                if let Some(group) = ring
                    .groups
                    .get(index)
                    .filter(|group| group.id != ring.current)
                {
                    self.push_endpoint_method(
                        ring_groups::group_request(&row, Some(&group.label), group.note.as_deref()),
                        outcome,
                    );
                }
            }
            (ClientContextMenuAction::RingUngroup, Some(row)) => {
                self.push_endpoint_method(ring_groups::group_request(&row, None, None), outcome);
            }
            (ClientContextMenuAction::RingNewGroup, Some(row)) => {
                self.overlay = Some(ClientShellOverlay::Rename(ClientRenameOverlay {
                    title: EDITOR_TITLE,
                    input: TextEditor::new("", false),
                    target: ClientRenameTarget::RingGroup {
                        panel: ring.panel,
                        members: vec![row],
                        creating: true,
                    },
                }));
            }
            (ClientContextMenuAction::RingEditTags, Some(row)) => {
                self.overlay = Some(ClientShellOverlay::Rename(ClientRenameOverlay {
                    title: ring_tags::EDITOR_TITLE,
                    input: TextEditor::new(&ring_tags::editor_line(&ring.tags), false),
                    target: ClientRenameTarget::RingTags {
                        row,
                        shown: ring.tags,
                        known: self
                            .snapshot
                            .as_deref()
                            .map(ring_tags::in_use)
                            .unwrap_or_default(),
                        marked: 0,
                    },
                }));
            }
            (ClientContextMenuAction::RingTagColour(index), Some(row)) => {
                // The colours open where the menu was, on the tag's own colour.
                let highlighted = ring
                    .tags
                    .get(index)
                    .and_then(|(_, colour)| *colour)
                    .map_or(0, usize::from);
                self.overlay = Some(ClientShellOverlay::ContextMenu(ClientContextMenuOverlay {
                    target: ClientContextMenuTarget::RingTagColours,
                    x: at.0,
                    y: at.1,
                    highlighted,
                    scroll: 0,
                    ring: Some(RingMenu {
                        panel: ring.panel,
                        row: Some(row),
                        current: ring.current,
                        groups: Vec::new(),
                        tags: ring.tags,
                        picking: Some(index),
                    }),
                }));
            }
            (ClientContextMenuAction::RingPickColour(colour), Some(row)) => {
                let mut tags = ring.tags;
                if let Some(tag) = ring.picking.and_then(|index| tags.get_mut(index)) {
                    tag.1 = Some(colour);
                    self.push_endpoint_method(ring_tags::request(&row, &tags), outcome);
                }
            }
            (ClientContextMenuAction::RingEditGroup, None) => {
                if let Some(group) = ring.groups.iter().find(|group| group.id == ring.current) {
                    self.overlay = Some(ClientShellOverlay::Rename(ClientRenameOverlay {
                        title: EDITOR_TITLE,
                        input: TextEditor::new(
                            &ring_groups::group_editor_line(&group.label, group.note.as_deref()),
                            false,
                        ),
                        target: ClientRenameTarget::RingGroup {
                            panel: ring.panel,
                            members: group.members.clone(),
                            creating: false,
                        },
                    }));
                }
            }
            _ => {}
        }
    }

    pub(super) fn activate_context_menu_item(
        &mut self,
        index: usize,
        outcome: &mut ClientShellInput,
    ) {
        let Some(ClientShellOverlay::ContextMenu(menu)) = self.overlay.take() else {
            return;
        };
        let Some(action) = menu.items().get(index).map(|item| item.action) else {
            outcome.repaint = true;
            return;
        };
        if matches!(
            action,
            ClientContextMenuAction::RingMoveToGroup(_)
                | ClientContextMenuAction::RingNewGroup
                | ClientContextMenuAction::RingUngroup
                | ClientContextMenuAction::RingEditGroup
                | ClientContextMenuAction::RingEditTags
                | ClientContextMenuAction::RingTagColour(_)
                | ClientContextMenuAction::RingPickColour(_)
        ) {
            self.activate_ring_context_action(menu.ring, (menu.x, menu.y), action, outcome);
            outcome.repaint = true;
            return;
        }
        match menu.target {
            ClientContextMenuTarget::Workspace {
                workspace_id,
                close_group,
                ..
            } => self.activate_workspace_context_action(workspace_id, close_group, action, outcome),
            ClientContextMenuTarget::Tab {
                tab_id,
                workspace_id,
            } => self.activate_tab_context_action(tab_id, workspace_id, action, outcome),
            ClientContextMenuTarget::Pane {
                pane_id,
                workspace_id,
                source_pane_id,
                right_click_passthrough,
                ..
            } => self.activate_pane_context_action(
                pane_id,
                workspace_id,
                source_pane_id,
                right_click_passthrough,
                action,
                outcome,
            ),
            ClientContextMenuTarget::Agent
            | ClientContextMenuTarget::RingHeader
            | ClientContextMenuTarget::RingTagColours => {}
        }
        outcome.repaint = true;
    }

    fn activate_workspace_context_action(
        &mut self,
        workspace_id: String,
        close_group: bool,
        action: ClientContextMenuAction,
        outcome: &mut ClientShellInput,
    ) {
        use crate::input::KeybindAction;

        match action {
            ClientContextMenuAction::Rename => {
                let label = self
                    .snapshot
                    .as_deref()
                    .and_then(|snapshot| {
                        snapshot
                            .workspaces
                            .iter()
                            .find(|workspace| workspace.workspace_id == workspace_id)
                    })
                    .map(|workspace| workspace.label.clone());
                if let Some(label) = label {
                    self.overlay = Some(ClientShellOverlay::Rename(ClientRenameOverlay {
                        title: "rename workspace",
                        input: TextEditor::new(&label, false),
                        target: ClientRenameTarget::Workspace { workspace_id },
                    }));
                }
            }
            ClientContextMenuAction::Close => {
                self.request_workspace_close(workspace_id, Some(close_group), outcome);
            }
            ClientContextMenuAction::NewWorktree => {
                self.begin_worktree_action_for(KeybindAction::NewWorktree, workspace_id, outcome)
            }
            ClientContextMenuAction::OpenWorktree => {
                self.begin_worktree_action_for(KeybindAction::OpenWorktree, workspace_id, outcome)
            }
            ClientContextMenuAction::RemoveWorktree => {
                self.begin_worktree_action_for(KeybindAction::RemoveWorktree, workspace_id, outcome)
            }
            ClientContextMenuAction::ToggleGroup => {
                let key = self.snapshot.as_deref().and_then(|snapshot| {
                    snapshot
                        .workspaces
                        .iter()
                        .find(|workspace| workspace.workspace_id == workspace_id)
                        .and_then(|workspace| workspace.worktree.as_ref())
                        .map(|worktree| worktree.key.clone())
                });
                if let Some(key) = key {
                    let endpoint_id = self.active_endpoint_id.clone();
                    self.toggle_collapsed_group(&endpoint_id, key);
                    self.persist_chrome_preferences(outcome);
                }
            }
            _ => {}
        }
    }

    fn activate_tab_context_action(
        &mut self,
        tab_id: String,
        workspace_id: String,
        action: ClientContextMenuAction,
        outcome: &mut ClientShellInput,
    ) {
        use crate::api::schema::{Method, TabTarget};

        self.push_endpoint_method(
            Method::TabFocus(TabTarget {
                tab_id: tab_id.clone(),
            }),
            outcome,
        );
        match action {
            ClientContextMenuAction::NewTab => {
                if self.config.prompt_new_tab_name {
                    let default_name = (self
                        .snapshot
                        .as_deref()
                        .map(|snapshot| {
                            snapshot
                                .tabs
                                .iter()
                                .filter(|tab| tab.workspace_id == workspace_id)
                                .count()
                        })
                        .unwrap_or(0)
                        + 1)
                    .to_string();
                    self.overlay = Some(ClientShellOverlay::Rename(ClientRenameOverlay {
                        title: "new tab",
                        input: TextEditor::new(&default_name, true),
                        target: ClientRenameTarget::NewTab {
                            workspace_id,
                            default_name,
                        },
                    }));
                } else {
                    self.push_endpoint_method(
                        Method::TabCreate(crate::api::schema::TabCreateParams {
                            workspace_id: Some(workspace_id),
                            cwd: None,
                            focus: true,
                            label: None,
                            env: Default::default(),
                        }),
                        outcome,
                    );
                }
            }
            ClientContextMenuAction::Rename => {
                let tab = self
                    .snapshot
                    .as_deref()
                    .and_then(|snapshot| snapshot.tabs.iter().find(|tab| tab.tab_id == tab_id));
                if let Some(tab) = tab {
                    self.overlay = Some(ClientShellOverlay::Rename(ClientRenameOverlay {
                        title: "rename tab",
                        input: TextEditor::new(&tab.label, false),
                        target: ClientRenameTarget::Tab {
                            tab_id,
                            auto_name: !tab.custom_label,
                            original_name: tab.label.clone(),
                        },
                    }));
                }
            }
            ClientContextMenuAction::Close => {
                self.request_tab_close(tab_id, outcome);
            }
            _ => {}
        }
    }

    fn activate_pane_context_action(
        &mut self,
        pane_id: String,
        workspace_id: String,
        source_pane_id: Option<String>,
        right_click_passthrough: bool,
        action: ClientContextMenuAction,
        outcome: &mut ClientShellInput,
    ) {
        use crate::api::schema::{
            Method, PaneInputSetParams, PaneRenameParams, PaneRightClickTarget, PaneSplitParams,
            PaneSwapParams, PaneTarget, PaneZoomMode, PaneZoomParams, SplitDirection,
        };

        match action {
            ClientContextMenuAction::RenamePane => {
                let label = self.snapshot.as_deref().and_then(|snapshot| {
                    snapshot
                        .panes
                        .iter()
                        .find(|pane| pane.pane_id == pane_id)
                        .and_then(|pane| pane.label.clone())
                });
                self.overlay = Some(ClientShellOverlay::Rename(ClientRenameOverlay {
                    title: "rename pane",
                    input: TextEditor::new(label.as_deref().unwrap_or_default(), label.is_none()),
                    target: ClientRenameTarget::Pane { pane_id },
                }));
            }
            ClientContextMenuAction::ClearPaneName => self.push_endpoint_method(
                Method::PaneRename(PaneRenameParams {
                    pane_id,
                    label: None,
                }),
                outcome,
            ),
            ClientContextMenuAction::SwapWithFocusedPane => {
                if let Some(source_pane_id) = source_pane_id {
                    self.push_endpoint_method(
                        Method::PaneSwap(PaneSwapParams {
                            pane_id: None,
                            direction: None,
                            source_pane_id: Some(source_pane_id.clone()),
                            target_pane_id: Some(pane_id),
                        }),
                        outcome,
                    );
                    self.push_endpoint_method(
                        Method::PaneFocus(PaneTarget {
                            pane_id: source_pane_id,
                        }),
                        outcome,
                    );
                }
            }
            ClientContextMenuAction::SplitRight | ClientContextMenuAction::SplitDown => {
                self.push_endpoint_method(
                    Method::PaneSplit(PaneSplitParams {
                        workspace_id: Some(workspace_id),
                        target_pane_id: Some(pane_id),
                        direction: if action == ClientContextMenuAction::SplitRight {
                            SplitDirection::Right
                        } else {
                            SplitDirection::Down
                        },
                        ratio: None,
                        cwd: None,
                        focus: true,
                        right_click: Default::default(),
                        env: Default::default(),
                    }),
                    outcome,
                );
            }
            ClientContextMenuAction::Zoom => self.push_endpoint_method(
                Method::PaneZoom(PaneZoomParams {
                    pane_id: Some(pane_id),
                    mode: PaneZoomMode::Toggle,
                }),
                outcome,
            ),
            ClientContextMenuAction::ToggleRightClickPassthrough => self.push_endpoint_method(
                Method::PaneInputSet(PaneInputSetParams {
                    pane_id,
                    right_click: if right_click_passthrough {
                        PaneRightClickTarget::Herdr
                    } else {
                        PaneRightClickTarget::Pane
                    },
                }),
                outcome,
            ),
            ClientContextMenuAction::ClosePane => self.request_pane_close(pane_id, outcome),
            _ => {}
        }
    }
}
