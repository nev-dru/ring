//! Ring sidebar behaviour: group headers, descriptions, collapse and markers.

use super::super::ring_groups::{GroupId, Panel};
use super::*;

fn space(
    id: &str,
    label: &str,
    tokens: &[(&str, &str)],
    status: AgentStatus,
    focused: bool,
) -> ClientShellWorkspace {
    let mut workspace = snapshot().workspaces[0].clone();
    workspace.workspace_id = id.into();
    workspace.label = label.into();
    workspace.custom_label = true;
    workspace.branch = None;
    workspace.focused = focused;
    workspace.agent_status = status;
    workspace.tokens = tokens
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
    workspace
}

fn projected(spaces: Vec<ClientShellWorkspace>) -> ClientShellSnapshot {
    let mut projected = snapshot();
    let focused = spaces
        .iter()
        .find(|space| space.focused)
        .map(|space| space.workspace_id.clone())
        .expect("one focused space");
    projected.focused_workspace_id = Some(focused.clone());
    projected.tabs[0].workspace_id = focused.clone();
    projected.panes[0].workspace_id = focused;
    projected.workspaces = spaces;
    for (index, workspace) in projected.workspaces.iter_mut().enumerate() {
        workspace.number = index + 1;
    }
    projected
}

fn shell(config: &Config, spaces: Vec<ClientShellWorkspace>) -> ClientShellState {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(config));
    state.set_snapshot(Box::new(projected(spaces)));
    state.set_pane_surface(surface());
    state
}

/// The text of each row of the spaces panel body, cut to the sidebar's width.
fn space_rows(state: &ClientShellState, frame: &FrameData) -> Vec<String> {
    let body = state.hits.workspace_body;
    frame_rows(frame)
        .into_iter()
        .skip(body.y as usize)
        .take(body.height as usize)
        .map(|row| {
            row.chars()
                .skip(body.x as usize)
                .take(body.width as usize)
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .filter(|row| !row.is_empty())
        .collect()
}

fn billing_spaces() -> Vec<ClientShellWorkspace> {
    vec![
        space("ws_s", "scratch", &[], AgentStatus::Idle, true),
        space(
            "ws_i",
            "invoices",
            &[("ring_group", "billing")],
            AgentStatus::Idle,
            false,
        ),
        space(
            "ws_r",
            "refunds",
            &[("ring_group", "billing")],
            AgentStatus::Blocked,
            false,
        ),
    ]
}

/// A row without the status icon a group header shows between its arrow and its name, so a
/// test can look for `▾ name` whatever the group's status is.
fn no_group_status(row: &str) -> String {
    let mut text = row.to_string();
    for arrow in ["▾ ", "▸ "] {
        for icon in ["● ", "○ ", "· ", "× ", "◐ ", "✓ "] {
            text = text.replace(&format!("{arrow}{icon}"), arrow);
        }
    }
    text
}

fn position(rows: &[String], needle: &str) -> usize {
    rows.iter()
        .position(|row| no_group_status(row).contains(needle))
        .unwrap_or_else(|| panic!("{needle:?} not in {rows:?}"))
}

#[test]
fn spaces_without_ring_tokens_render_no_headers_and_keep_snapshot_order() {
    let mut state = shell(
        &Config::default(),
        vec![
            space("ws_a", "alpha", &[], AgentStatus::Idle, true),
            space("ws_b", "beta", &[], AgentStatus::Idle, false),
            space("ws_c", "gamma", &[], AgentStatus::Idle, false),
        ],
    );
    let frame = state.compose(106, 30).expect("frame");
    let rows = space_rows(&state, &frame);
    assert_eq!(rows.len(), 3, "rows: {rows:?}");
    assert!(position(&rows, "alpha") < position(&rows, "beta"));
    assert!(position(&rows, "beta") < position(&rows, "gamma"));
    assert!(
        rows.iter().all(|row| !row.contains('▾')
            && !row.contains('▸')
            && !row.contains("---")
            && !row.contains("ungrouped")),
        "rows: {rows:?}"
    );
    assert!(state.hits.ring_headers.is_empty());
    let order: Vec<_> = state
        .hits
        .workspaces
        .iter()
        .map(|hit| hit.workspace_id.as_str())
        .collect();
    assert_eq!(order, ["ws_a", "ws_b", "ws_c"]);
}

#[test]
fn spaces_group_headers_show_arrow_name_count_and_urgency() {
    let mut state = shell(&Config::default(), billing_spaces());
    let frame = state.compose(106, 30).expect("frame");
    let rows = space_rows(&state, &frame);
    let blocked = status_icon(AgentStatus::Blocked, state.config.status_indicators);
    let header = position(&rows, "▾ billing");
    assert!(rows[header].contains("2"), "header: {:?}", rows[header]);
    assert!(rows[header].contains(blocked), "header: {:?}", rows[header]);
    assert_eq!(position(&rows, "invoices"), header + 1);
    assert_eq!(position(&rows, "refunds"), header + 2);
    let ungrouped = position(&rows, "▾ ---");
    assert_eq!(ungrouped, header + 3);
    assert!(rows[ungrouped].contains("1"));
    assert_eq!(position(&rows, "scratch"), ungrouped + 1);
    assert_eq!(
        state
            .hits
            .ring_headers
            .iter()
            .map(|hit| (hit.panel, hit.id.clone(), hit.collapsed))
            .collect::<Vec<_>>(),
        vec![
            (Panel::Spaces, GroupId::Named("billing".into()), false),
            (Panel::Spaces, GroupId::Ungrouped, false),
        ]
    );
    let order: Vec<_> = state
        .hits
        .workspaces
        .iter()
        .map(|hit| hit.workspace_id.as_str())
        .collect();
    assert_eq!(order, ["ws_i", "ws_r", "ws_s"]);
}

#[test]
fn space_group_description_draws_dim_on_one_line_and_truncates() {
    let note = "n".repeat(60);
    let mut spaces = billing_spaces();
    spaces[1].tokens.push(("ring_group_note".into(), note));
    let mut state = shell(&Config::default(), spaces);
    let frame = state.compose(106, 30).expect("frame");
    let rows = space_rows(&state, &frame);
    let header = position(&rows, "▾ billing");
    let description = &rows[header + 1];
    assert!(description.starts_with(" │ nnn"), "row: {description:?}");
    assert!(description.ends_with('…'), "row: {description:?}");
    assert!(description.chars().count() <= state.hits.workspace_body.width as usize);
    assert_eq!(position(&rows, "invoices"), header + 2);
    let (x, y) = cell_symbol_position(&frame, state.hits.workspace_body, "nnn");
    let cell = &frame.cells[y as usize * frame.width as usize + x as usize];
    assert!(
        Modifier::from_bits_truncate(cell.modifier).contains(Modifier::DIM),
        "description should be dim"
    );

    // No description, no extra row.
    let mut plain = shell(&Config::default(), billing_spaces());
    let frame = plain.compose(106, 30).expect("frame");
    let rows = space_rows(&plain, &frame);
    assert_eq!(
        position(&rows, "invoices"),
        position(&rows, "▾ billing") + 1
    );
}

#[test]
fn collapsed_space_group_hides_members_but_keeps_the_focused_one() {
    let mut spaces = billing_spaces();
    spaces[0].focused = false;
    spaces[2].focused = true; // refunds
    spaces[1]
        .tokens
        .push(("ring_group_note".into(), "Q4 rework".into()));
    let mut state = shell(&Config::default(), spaces);
    state.collapsed_groups.insert("ring:billing".into());
    let frame = state.compose(106, 30).expect("frame");
    let rows = space_rows(&state, &frame);
    let header = position(&rows, "▸ billing");
    assert!(rows[header].contains("2"));
    assert!(rows[header + 1].contains("Q4 rework"));
    assert!(rows[header + 2].contains("refunds"));
    assert!(rows.iter().all(|row| !row.contains("invoices")));
    assert!(state.hits.ring_headers[0].collapsed);
}

#[test]
fn collapsed_space_group_counts_worktree_children() {
    let worktree = |linked: bool| {
        Some(ClientShellWorktree {
            key: "repo".into(),
            label: "repo".into(),
            is_linked_worktree: linked,
        })
    };
    let mut parent = space(
        "ws_p",
        "parent",
        &[("ring_group", "billing")],
        AgentStatus::Idle,
        false,
    );
    parent.worktree = worktree(false);
    let mut child_one = space("ws_c1", "child-one", &[], AgentStatus::Idle, false);
    child_one.worktree = worktree(true);
    let mut child_two = space("ws_c2", "child-two", &[], AgentStatus::Blocked, false);
    child_two.worktree = worktree(true);
    let mut state = shell(
        &Config::default(),
        vec![
            space("ws_s", "scratch", &[], AgentStatus::Idle, true),
            parent,
            child_one,
            child_two,
        ],
    );
    state.collapsed_groups.insert("ring:billing".into());
    let frame = state.compose(106, 30).expect("frame");
    let rows = space_rows(&state, &frame);
    let blocked = status_icon(AgentStatus::Blocked, state.config.status_indicators);
    let header = position(&rows, "▸ billing");
    assert!(rows[header].contains("3"), "header: {:?}", rows[header]);
    assert!(rows[header].contains(blocked), "header: {:?}", rows[header]);
    assert!(rows.iter().all(|row| !row.contains("child")));
}

#[test]
fn scroll_metrics_match_drawn_rows_with_row_gap() {
    let mut config = Config::default();
    config.ui.sidebar.spaces.row_gap = 1;
    let mut spaces = vec![space("ws_s", "scratch", &[], AgentStatus::Idle, true)];
    for group in ["a", "b", "c"] {
        for n in 0..6 {
            spaces.push(space(
                &format!("ws_{group}{n}"),
                &format!("{group}{n}"),
                &[("ring_group", group)],
                AgentStatus::Idle,
                false,
            ));
        }
    }
    let mut state = shell(&config, spaces);
    for group in ["a", "b", "c"] {
        state.collapsed_groups.insert(format!("ring:{group}"));
    }
    let frame = state.compose(106, 40).expect("frame");
    let rows = space_rows(&state, &frame);
    // Three collapsed headers, the ungrouped header and one space: nothing to scroll.
    assert_eq!(rows.len(), 5, "rows: {rows:?}");
    assert_eq!(state.hits.workspace_max_scroll, 0);
}

#[test]
fn keyboard_space_order_follows_the_display_order_including_hidden_members() {
    let mut state = shell(&Config::default(), billing_spaces());
    state.collapsed_groups.insert("ring:billing".into());
    state.compose(106, 30).expect("frame");
    let snapshot = state.snapshot.as_deref().expect("snapshot");
    let order: Vec<_> = state
        .navigation_workspace_entries(snapshot)
        .iter()
        .map(|entry| snapshot.workspaces[entry.index].workspace_id.as_str())
        .collect();
    assert_eq!(order, ["ws_i", "ws_r", "ws_s"]);
}

#[test]
fn second_machine_view_ignores_ring_groups() {
    let (mut state, _remote) = super::endpoints::state_with_remote();
    let mut projected = projected(billing_spaces());
    projected.boot_id = state.snapshot.as_deref().expect("snapshot").boot_id.clone();
    state.set_snapshot(Box::new(projected));
    state.collapsed_groups.insert("ring:billing".into());
    let frame = state.compose(106, 40).expect("frame");
    let text = frame_rows(&frame).join("\n");
    let text = no_group_status(&text);
    assert!(!text.contains("▾ billing") && !text.contains("▸ billing"));
    assert!(!text.contains("ungrouped") && !text.contains("▾ ---"));
    for label in ["scratch", "invoices", "refunds"] {
        assert!(text.contains(label), "{label} missing from: {text}");
    }
    assert!(state.hits.ring_headers.is_empty());
    let snapshot = state.snapshot.as_deref().expect("snapshot");
    let order: Vec<_> = state
        .navigation_workspace_entries(snapshot)
        .iter()
        .map(|entry| snapshot.workspaces[entry.index].workspace_id.as_str())
        .collect();
    assert_eq!(order, ["ws_s", "ws_i", "ws_r"]);
}

// ---- agents panel ----

fn agent(
    pane: &str,
    name: &str,
    tokens: &[(&str, &str)],
    status: AgentStatus,
    seq: u64,
    focused: bool,
) -> ClientShellAgent {
    ClientShellAgent {
        pane_id: pane.into(),
        workspace_id: "ws_1".into(),
        tab_id: "tab_1".into(),
        name: Some(name.into()),
        display_agent: None,
        agent: Some("claude".into()),
        title: None,
        terminal_title: None,
        terminal_title_stripped: None,
        agent_status: status,
        state_change_seq: seq,
        state_labels: Vec::new(),
        tokens: tokens
            .iter()
            .map(|(key, value)| (key.to_string(), value.to_string()))
            .collect(),
        focused,
    }
}

fn agent_shell(
    sort: crate::config::AgentPanelSortConfig,
    agents: Vec<ClientShellAgent>,
) -> ClientShellState {
    let mut config = Config::default();
    config.ui.agent_panel_sort = sort;
    config.ui.sidebar.agents.rows = vec![vec![crate::config::AgentSidebarToken::Agent]];
    let mut projected = snapshot();
    projected.focused_pane_id = agents
        .iter()
        .find(|agent| agent.focused)
        .map(|agent| agent.pane_id.clone());
    projected.agents = agents;
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&config));
    state.set_snapshot(Box::new(projected));
    state.set_pane_surface(surface());
    state
}

/// The text of each drawn row of the agents panel body (untrimmed on the left).
fn agent_rows_text(state: &ClientShellState, frame: &FrameData) -> Vec<String> {
    let body = state.hits.agent_body;
    frame_rows(frame)
        .into_iter()
        .skip(body.y as usize)
        .take(body.height as usize)
        .map(|row| {
            row.chars()
                .skip(body.x as usize)
                .take(body.width as usize)
                .collect::<String>()
                .trim_end_matches(['«', ' '])
                .to_string()
        })
        .filter(|row| !row.is_empty())
        .collect()
}

/// The agents panel title row (" agents ... priority").
fn agent_header_text(state: &ClientShellState, frame: &FrameData) -> String {
    let body = state.hits.agent_body;
    frame_rows(frame)[body.y as usize - 2]
        .chars()
        .skip(body.x as usize)
        .take(body.width as usize)
        .collect()
}

fn agent_hit_order(state: &ClientShellState) -> Vec<&str> {
    state
        .hits
        .agents
        .iter()
        .map(|(_, pane)| pane.as_str())
        .collect()
}

use crate::config::AgentPanelSortConfig::{Priority, Spaces};

#[test]
fn agents_without_ring_tokens_have_no_gutter_headers_or_waiting_count() {
    let mut state = agent_shell(
        Priority,
        vec![
            agent("p1", "one", &[], AgentStatus::Idle, 1, true),
            agent("p2", "two", &[], AgentStatus::Blocked, 2, false),
        ],
    );
    let frame = state.compose(106, 30).expect("frame");
    let rows = agent_rows_text(&state, &frame);
    assert_eq!(rows, [" two", " one"]);
    let header = agent_header_text(&state, &frame);
    assert!(header.contains("priority") && !header.contains("waiting"));
    assert!(state.hits.ring_headers.is_empty());
}

#[test]
fn a_click_hides_the_agent_groups_and_a_second_click_brings_them_back() {
    let click = |state: &mut ClientShellState, rect: Rect| {
        state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: rect.x,
            row: rect.y,
            modifiers: KeyModifiers::empty(),
        })]);
    };
    let mut state = agent_shell(Spaces, grouped_agents());
    state.collapsed_groups.insert("ring-agents:beta".into());
    let frame = state.compose(106, 40).expect("frame");
    let grouped = agent_rows_text(&state, &frame);
    assert!(agent_header_text(&state, &frame).contains(" groups "));
    assert!(grouped.iter().any(|row| row.contains('▾')), "{grouped:?}");
    let toggle = state.hits.agent_groups_toggle;
    assert_eq!(toggle.width, "groups".len() as u16);

    // One click: every agent in one list, in the panel's order, with no headers or guide.
    click(&mut state, toggle);
    let frame = state.compose(106, 40).expect("frame");
    let flat = agent_rows_text(&state, &frame);
    assert_eq!(flat, [" a-one", " a-two", " b-one", " free"]);
    assert!(agent_header_text(&state, &frame).contains(" flat "));
    assert!(state.hits.ring_headers.is_empty());

    // A second click: the same groups again, the collapsed one still collapsed.
    let toggle = state.hits.agent_groups_toggle;
    click(&mut state, toggle);
    let frame = state.compose(106, 40).expect("frame");
    assert_eq!(agent_rows_text(&state, &frame), grouped);

    // With no groups there is nothing to hide, and no label.
    let mut state = agent_shell(
        Spaces,
        vec![agent("u1", "free", &[], AgentStatus::Idle, 1, true)],
    );
    let frame = state.compose(106, 40).expect("frame");
    assert_eq!(state.hits.agent_groups_toggle, Rect::default());
    assert!(!agent_header_text(&state, &frame).contains("groups"));
}

#[test]
fn in_a_group_the_marker_takes_the_guide_column_so_rows_line_up_with_the_header() {
    let mut state = agent_shell(
        Spaces,
        vec![
            agent(
                "p1",
                "one",
                &[("ring_group", "alpha"), ("ring_mark", "cur")],
                AgentStatus::Idle,
                1,
                true,
            ),
            agent(
                "p2",
                "two",
                &[("ring_group", "alpha")],
                AgentStatus::Idle,
                2,
                false,
            ),
            agent(
                "p3",
                "three",
                &[("ring_group", "alpha"), ("ring_mark", "next")],
                AgentStatus::Idle,
                3,
                false,
            ),
        ],
    );
    let frame = state.compose(106, 30).expect("frame");
    let rows = agent_rows_text(&state, &frame);
    // No extra indent for the marker: a marked row starts where an unmarked one does.
    // The header runs on as a line to the panel's edge, which sets it apart from the rows.
    let (header, rule) = rows[0].split_at(rows[0].find('─').expect("a rule"));
    assert_eq!(header, " ▾ ○ alpha  3 ");
    assert!(
        rule.chars().count() >= 5 && rule.chars().all(|c| c == '─'),
        "{rule:?}"
    );
    assert_eq!(rows[1..], [" ▶ one", " │ two", " › three"]);
}

#[test]
fn agent_gutter_shows_current_next_previous_markers() {
    let mut state = agent_shell(
        Spaces,
        vec![
            agent(
                "p1",
                "one",
                &[("ring_mark", "cur")],
                AgentStatus::Idle,
                1,
                true,
            ),
            agent(
                "p2",
                "two",
                &[("ring_mark", "next")],
                AgentStatus::Idle,
                2,
                false,
            ),
            agent(
                "p3",
                "three",
                &[("ring_mark", "prev")],
                AgentStatus::Idle,
                3,
                false,
            ),
            agent("p4", "four", &[], AgentStatus::Idle, 4, false),
        ],
    );
    let frame = state.compose(106, 30).expect("frame");
    let rows = agent_rows_text(&state, &frame);
    assert_eq!(rows, ["▶  one", "›  two", "↩  three", "   four"]);
    let (x, y) = cell_symbol_position(&frame, state.hits.agent_body, "↩");
    let previous = &frame.cells[y as usize * frame.width as usize + x as usize];
    assert!(Modifier::from_bits_truncate(previous.modifier).contains(Modifier::DIM));
    let (x, y) = cell_symbol_position(&frame, state.hits.agent_body, "▶");
    let current = &frame.cells[y as usize * frame.width as usize + x as usize];
    let (x, y) = cell_symbol_position(&frame, state.hits.agent_body, "›");
    let next = &frame.cells[y as usize * frame.width as usize + x as usize];
    assert_ne!(
        current.fg, next.fg,
        "current and next use different colours"
    );
    assert_ne!(next.fg, previous.fg);
}

#[test]
fn agents_header_shows_waiting_count_beside_the_sort_label() {
    let mut state = agent_shell(
        Priority,
        vec![
            agent(
                "p1",
                "one",
                &[("ring_wait", "1")],
                AgentStatus::Done,
                1,
                false,
            ),
            agent(
                "p2",
                "two",
                &[("ring_wait", "1")],
                AgentStatus::Done,
                2,
                false,
            ),
            agent(
                "p3",
                "three",
                &[("ring_wait", "")],
                AgentStatus::Idle,
                3,
                true,
            ),
        ],
    );
    // The default sidebar is too narrow for the words, so it shows the bare number.
    let frame = state.compose(106, 30).expect("frame");
    let header = agent_header_text(&state, &frame);
    assert!(header.contains(" 2 priority"), "header: {header:?}");
    assert!(!header.contains("waiting"), "header: {header:?}");

    state.sidebar_width = 40;
    let frame = state.compose(106, 30).expect("frame");
    let header = agent_header_text(&state, &frame);
    assert!(header.contains("2 waiting"), "header: {header:?}");
    assert!(
        header.trim_end().ends_with("priority"),
        "header: {header:?}"
    );
    assert!(header.find("2 waiting").unwrap() < header.find("priority").unwrap());
    // Only the sort label toggles the sort.
    assert_eq!(state.hits.agent_sort_toggle.width, "priority".len() as u16);
}

#[test]
fn agent_groups_sort_groups_first_then_priority_inside_a_group() {
    let mut state = agent_shell(
        Priority,
        vec![
            agent(
                "a_idle",
                "a-idle",
                &[("ring_group", "alpha")],
                AgentStatus::Idle,
                1,
                true,
            ),
            agent(
                "u_blocked",
                "u-blocked",
                &[],
                AgentStatus::Blocked,
                2,
                false,
            ),
            agent(
                "b_idle",
                "b-idle",
                &[("ring_group", "beta")],
                AgentStatus::Idle,
                3,
                false,
            ),
            agent(
                "b_blocked",
                "b-blocked",
                &[("ring_group", "beta")],
                AgentStatus::Blocked,
                4,
                false,
            ),
        ],
    );
    let frame = state.compose(106, 40).expect("frame");
    let rows = agent_rows_text(&state, &frame);
    // Strip the indent and the group guide line.
    let plain: Vec<String> = rows.iter().map(|row| no_group_status(row)).collect();
    let names: Vec<_> = plain
        .iter()
        .map(|row| row.trim_start_matches([' ', '│']).trim_end())
        .collect();
    // The status comes before the name: an idle group, then a blocked one.
    assert!(rows[0].starts_with(" ▾ ○ alpha"), "rows: {rows:?}");
    assert!(rows[2].starts_with(" ▾ ● beta"), "rows: {rows:?}");
    assert!(names[0].starts_with("▾ alpha"), "rows: {rows:?}");
    assert_eq!(names[1], "a-idle");
    assert!(names[2].starts_with("▾ beta"));
    assert_eq!(&names[3..5], ["b-blocked", "b-idle"]);
    assert!(names[5].starts_with("▾ ---"));
    assert_eq!(names[6], "u-blocked");
    assert_eq!(
        agent_hit_order(&state),
        ["a_idle", "b_blocked", "b_idle", "u_blocked"]
    );
    let blocked = status_icon(AgentStatus::Blocked, state.config.status_indicators);
    assert!(names[2].contains('2') && rows[2].contains(blocked));
}

#[test]
fn agent_view_order_does_not_duplicate_headers() {
    let mut state = agent_shell(
        Spaces,
        vec![
            agent(
                "g1",
                "g-one",
                &[("ring_group", "gee")],
                AgentStatus::Idle,
                1,
                true,
            ),
            agent(
                "h1",
                "h-one",
                &[("ring_group", "aitch")],
                AgentStatus::Idle,
                2,
                false,
            ),
            agent(
                "g2",
                "g-two",
                &[("ring_group", "gee")],
                AgentStatus::Idle,
                3,
                false,
            ),
        ],
    );
    let mut projected = (**state.snapshot.as_ref().expect("snapshot")).clone();
    projected.agent_view_label = Some("mine".into());
    projected.agent_order = vec!["g2".into(), "h1".into(), "g1".into()];
    state.set_snapshot(Box::new(projected));
    let frame = state.compose(106, 40).expect("frame");
    let rows = agent_rows_text(&state, &frame);
    let headers = |name: &str| {
        let wanted = format!("▾ {name}");
        rows.iter()
            .filter(|row| no_group_status(row).contains(&wanted))
            .count()
    };
    assert_eq!((headers("gee"), headers("aitch")), (1, 1));
    // Groups by name; the view's order is kept inside each group.
    assert_eq!(agent_hit_order(&state), ["h1", "g2", "g1"]);
}

#[test]
fn collapsed_agent_group_shows_count_and_keeps_focused_agent() {
    let mut state = agent_shell(
        Spaces,
        vec![
            agent(
                "a1",
                "a-one",
                &[("ring_group", "alpha")],
                AgentStatus::Idle,
                1,
                false,
            ),
            agent(
                "a2",
                "a-two",
                &[("ring_group", "alpha")],
                AgentStatus::Idle,
                2,
                true,
            ),
            agent(
                "a3",
                "a-three",
                &[("ring_group", "alpha")],
                AgentStatus::Idle,
                3,
                false,
            ),
        ],
    );
    state.collapsed_groups.insert("ring-agents:alpha".into());
    let frame = state.compose(106, 40).expect("frame");
    let rows = agent_rows_text(&state, &frame);
    assert_eq!(rows.len(), 2, "rows: {rows:?}");
    assert!(no_group_status(&rows[0]).contains("▸ alpha") && rows[0].contains('3'));
    assert_eq!(rows[1].trim_start_matches([' ', '│']), "a-two");
    assert!(state
        .hits
        .ring_headers
        .iter()
        .any(|hit| hit.panel == Panel::Agents && hit.collapsed));
}

#[test]
fn next_agent_walks_display_order_and_scrolls_to_a_drawn_row() {
    use crate::input::KeybindAction;
    let mut agents = Vec::new();
    for n in 0..10 {
        agents.push(agent(
            &format!("u{n}"),
            &format!("free-{n}"),
            &[],
            AgentStatus::Idle,
            n,
            n == 9,
        ));
    }
    for n in 0..20 {
        agents.push(agent(
            &format!("g{n}"),
            &format!("grouped-{n}"),
            &[("ring_group", "big")],
            AgentStatus::Idle,
            100 + n,
            false,
        ));
    }
    let mut state = agent_shell(Spaces, agents);
    state.collapsed_groups.insert("ring-agents:big".into());
    // Display order: the collapsed "big" group first, then the ungrouped agents.
    let mut focused = "u9".to_string();
    for expected in ["g0", "g1", "g2", "g3", "g4"] {
        state.compose(106, 16).expect("frame");
        let method = state
            .endpoint_method_for_action(KeybindAction::NextAgent)
            .expect("next agent");
        let crate::api::schema::Method::PaneFocus(target) = method else {
            panic!("next agent should focus a pane");
        };
        assert_eq!(target.pane_id, expected, "after {focused}");
        focused = target.pane_id.clone();
        // The server would now report the new focus.
        let mut projected = (**state.snapshot.as_ref().expect("snapshot")).clone();
        for agent in &mut projected.agents {
            agent.focused = agent.pane_id == focused;
        }
        projected.focused_pane_id = Some(focused.clone());
        state.set_snapshot(Box::new(projected));
        state.compose(106, 16).expect("frame");
        assert!(
            agent_hit_order(&state).contains(&focused.as_str()),
            "{focused} should be drawn after navigating to it"
        );
    }
}

#[test]
fn focus_agent_n_targets_the_nth_agent_in_display_order() {
    use crate::input::KeybindAction;
    let mut state = agent_shell(
        Spaces,
        vec![
            agent("u1", "free", &[], AgentStatus::Idle, 1, true),
            agent(
                "z1",
                "zed",
                &[("ring_group", "zeta")],
                AgentStatus::Idle,
                2,
                false,
            ),
            agent(
                "a1",
                "ay",
                &[("ring_group", "alpha")],
                AgentStatus::Idle,
                3,
                false,
            ),
        ],
    );
    state.compose(106, 30).expect("frame");
    // Display order is alpha, zeta, then ungrouped; headers are not counted.
    let method = state.endpoint_method_for_action(KeybindAction::FocusAgent(0));
    assert!(matches!(
        method,
        Some(crate::api::schema::Method::PaneFocus(target)) if target.pane_id == "a1"
    ));
    let method = state.endpoint_method_for_action(KeybindAction::FocusAgent(2));
    assert!(matches!(
        method,
        Some(crate::api::schema::Method::PaneFocus(target)) if target.pane_id == "u1"
    ));
}

#[test]
fn second_machine_agents_panel_ignores_ring_tokens() {
    let (mut state, _remote) = super::endpoints::state_with_remote();
    let mut projected = (**state.snapshot.as_ref().expect("snapshot")).clone();
    projected.agents = vec![agent(
        "pane_1",
        "one",
        &[
            ("ring_mark", "cur"),
            ("ring_group", "alpha"),
            ("ring_wait", "1"),
        ],
        AgentStatus::Idle,
        1,
        true,
    )];
    state.set_snapshot(Box::new(projected));
    let frame = state.compose(106, 40).expect("frame");
    let text = frame_rows(&frame).join("\n");
    let text = no_group_status(&text);
    assert!(!text.contains('▶') && !text.contains("▾ alpha") && !text.contains("waiting"));
    assert!(state.hits.ring_headers.is_empty());
}

// ---- mouse ----

use crate::api::schema::Method;
use crossterm::event::{KeyModifiers, MouseButton, MouseEventKind};

/// Send one mouse event and return the endpoint requests it produced.
fn mouse(state: &mut ClientShellState, kind: MouseEventKind, column: u16, row: u16) -> Vec<Method> {
    let outcome = state.handle_raw_events(vec![RawInputEvent::Mouse(MouseEvent {
        kind,
        column,
        row,
        modifiers: KeyModifiers::empty(),
    })]);
    outcome
        .actions
        .iter()
        .filter_map(|action| match action {
            ClientShellAction::Endpoint { request, .. } => Some(request.method.clone()),
            _ => None,
        })
        .collect()
}

const DOWN: MouseEventKind = MouseEventKind::Down(MouseButton::Left);
const DRAG: MouseEventKind = MouseEventKind::Drag(MouseButton::Left);
const UP: MouseEventKind = MouseEventKind::Up(MouseButton::Left);

fn header_row(state: &ClientShellState, panel: Panel, name: Option<&str>) -> Rect {
    let id = super::super::ring_groups::group_id(name);
    state
        .hits
        .ring_headers
        .iter()
        .find(|hit| hit.panel == panel && hit.id == id)
        .unwrap_or_else(|| panic!("no {panel:?} header for {name:?}"))
        .area
}

fn agent_rect(state: &ClientShellState, pane: &str) -> Rect {
    state
        .hits
        .agents
        .iter()
        .find(|(_, id)| id == pane)
        .unwrap_or_else(|| panic!("agent {pane} not drawn"))
        .0
}

fn space_rect(state: &ClientShellState, workspace: &str) -> Rect {
    state
        .hits
        .workspaces
        .iter()
        .find(|hit| hit.workspace_id == workspace)
        .unwrap_or_else(|| panic!("space {workspace} not drawn"))
        .rect
}

fn grouped_agents() -> Vec<ClientShellAgent> {
    vec![
        agent(
            "a1",
            "a-one",
            &[("ring_group", "alpha")],
            AgentStatus::Idle,
            1,
            true,
        ),
        agent(
            "a2",
            "a-two",
            &[("ring_group", "alpha")],
            AgentStatus::Idle,
            2,
            false,
        ),
        agent(
            "b1",
            "b-one",
            &[("ring_group", "beta"), ("ring_group_note", "beta things")],
            AgentStatus::Idle,
            3,
            false,
        ),
        agent("u1", "free", &[], AgentStatus::Idle, 4, false),
    ]
}

fn token_patch(method: &Method) -> (&str, Vec<(&str, Option<&str>)>) {
    let (id, tokens) = match method {
        Method::PaneReportMetadata(params) => {
            assert_eq!(params.source, "ring");
            (params.pane_id.as_str(), &params.tokens)
        }
        Method::WorkspaceReportMetadata(params) => {
            assert_eq!(params.source, "ring");
            (params.workspace_id.as_str(), &params.tokens)
        }
        other => panic!("expected a metadata report, got {other:?}"),
    };
    let mut tokens: Vec<_> = tokens
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_deref()))
        .collect();
    tokens.sort();
    (id, tokens)
}

#[test]
fn clicking_a_header_toggles_its_collapse_key_and_sends_nothing() {
    let mut state = shell(&Config::default(), billing_spaces());
    state.compose(106, 30).expect("frame");
    let header = header_row(&state, Panel::Spaces, Some("billing"));
    assert!(mouse(&mut state, DOWN, header.x + 2, header.y).is_empty());
    assert!(mouse(&mut state, UP, header.x + 2, header.y).is_empty());
    assert!(state.collapsed_groups.contains("ring:billing"));
    state.compose(106, 30).expect("frame");
    let header = header_row(&state, Panel::Spaces, Some("billing"));
    assert!(mouse(&mut state, DOWN, header.x + 2, header.y).is_empty());
    assert!(mouse(&mut state, UP, header.x + 2, header.y).is_empty());
    assert!(!state.collapsed_groups.contains("ring:billing"));

    let mut state = agent_shell(Spaces, grouped_agents());
    state.compose(106, 40).expect("frame");
    let header = header_row(&state, Panel::Agents, Some("beta"));
    assert!(mouse(&mut state, DOWN, header.x + 2, header.y).is_empty());
    assert!(mouse(&mut state, UP, header.x + 2, header.y).is_empty());
    assert!(state.collapsed_groups.contains("ring-agents:beta"));
}

#[test]
fn agent_row_focuses_on_release_not_on_press() {
    let mut state = agent_shell(Spaces, grouped_agents());
    state.compose(106, 40).expect("frame");
    let row = agent_rect(&state, "a2");
    assert!(mouse(&mut state, DOWN, row.x + 3, row.y).is_empty());
    let released = mouse(&mut state, UP, row.x + 3, row.y);
    assert!(
        matches!(&released[..], [Method::PaneFocus(target)] if target.pane_id == "a2"),
        "got {released:?}"
    );
}

#[test]
fn dragging_an_agent_onto_another_group_regroups_without_focusing() {
    let mut state = agent_shell(Spaces, grouped_agents());
    state.compose(106, 40).expect("frame");
    let from = agent_rect(&state, "a2");
    let to = agent_rect(&state, "b1");
    assert!(mouse(&mut state, DOWN, from.x + 3, from.y).is_empty());
    assert!(mouse(&mut state, DRAG, to.x + 3, to.y).is_empty());
    let released = mouse(&mut state, UP, to.x + 3, to.y);
    assert_eq!(released.len(), 1, "got {released:?}");
    assert_eq!(
        token_patch(&released[0]),
        (
            "a2",
            vec![
                ("ring_group", Some("beta")),
                ("ring_group_note", Some("beta things"))
            ]
        )
    );
}

#[test]
fn dragging_an_agent_within_its_own_group_does_nothing() {
    let mut state = agent_shell(Spaces, grouped_agents());
    state.compose(106, 40).expect("frame");
    let from = agent_rect(&state, "a2");
    let to = agent_rect(&state, "a1");
    assert!(mouse(&mut state, DOWN, from.x + 3, from.y).is_empty());
    assert!(mouse(&mut state, UP, to.x + 3, to.y).is_empty());
}

#[test]
fn dropping_an_agent_on_ungrouped_clears_the_group_and_note() {
    let mut state = agent_shell(Spaces, grouped_agents());
    state.compose(106, 40).expect("frame");
    let from = agent_rect(&state, "b1");
    let to = agent_rect(&state, "u1");
    assert!(mouse(&mut state, DOWN, from.x + 3, from.y).is_empty());
    let released = mouse(&mut state, UP, to.x + 3, to.y);
    assert_eq!(released.len(), 1, "got {released:?}");
    assert_eq!(
        token_patch(&released[0]),
        ("b1", vec![("ring_group", None), ("ring_group_note", None)])
    );
}

#[test]
fn a_press_whose_release_never_arrives_cannot_regroup_later() {
    let mut state = agent_shell(Spaces, grouped_agents());
    state.compose(106, 40).expect("frame");
    let pressed = agent_rect(&state, "a2");
    assert!(mouse(&mut state, DOWN, pressed.x + 3, pressed.y).is_empty());
    // The pointer left the window: no release ever arrives. Later, a header is clicked.
    let header = header_row(&state, Panel::Agents, Some("beta"));
    assert!(mouse(&mut state, DOWN, header.x + 2, header.y).is_empty());
    assert!(mouse(&mut state, UP, header.x + 2, header.y).is_empty());
    assert!(state.collapsed_groups.contains("ring-agents:beta"));
}

fn two_group_spaces() -> Vec<ClientShellWorkspace> {
    vec![
        space("ws_s", "scratch", &[], AgentStatus::Idle, true),
        space(
            "ws_i",
            "invoices",
            &[("ring_group", "billing"), ("ring_group_note", "Q4 rework")],
            AgentStatus::Idle,
            false,
        ),
        space(
            "ws_r",
            "refunds",
            &[("ring_group", "billing")],
            AgentStatus::Idle,
            false,
        ),
        space(
            "ws_t",
            "tools",
            &[("ring_group", "infra")],
            AgentStatus::Idle,
            false,
        ),
    ]
}

#[test]
fn dragging_a_space_onto_another_group_regroups_without_moving_it() {
    let mut state = shell(&Config::default(), two_group_spaces());
    state.compose(106, 40).expect("frame");
    let from = space_rect(&state, "ws_t");
    let to = space_rect(&state, "ws_r");
    assert!(mouse(&mut state, DOWN, from.x + 3, from.y).is_empty());
    assert!(mouse(&mut state, DRAG, to.x + 3, to.y).is_empty());
    let released = mouse(&mut state, UP, to.x + 3, to.y);
    assert_eq!(released.len(), 1, "got {released:?}");
    assert_eq!(
        token_patch(&released[0]),
        (
            "ws_t",
            vec![
                ("ring_group", Some("billing")),
                ("ring_group_note", Some("Q4 rework"))
            ]
        )
    );
}

#[test]
fn dragging_a_space_within_its_group_keeps_herdrs_reorder() {
    let mut state = shell(&Config::default(), two_group_spaces());
    state.compose(106, 40).expect("frame");
    let from = space_rect(&state, "ws_r");
    // herdr's drop slots sit on the line above a row, so "before invoices" is one row up.
    let to = space_rect(&state, "ws_i");
    let to = Rect::new(to.x, to.y - 1, to.width, 1);
    assert!(mouse(&mut state, DOWN, from.x + 3, from.y).is_empty());
    assert!(mouse(&mut state, DRAG, to.x + 3, to.y).is_empty());
    let released = mouse(&mut state, UP, to.x + 3, to.y);
    assert!(
        matches!(&released[..], [Method::WorkspaceMove(params)] if params.workspace_id == "ws_r"),
        "got {released:?}"
    );
}

#[test]
fn dropping_a_space_on_ungrouped_clears_the_group_and_note() {
    let mut state = shell(&Config::default(), two_group_spaces());
    state.compose(106, 40).expect("frame");
    let from = space_rect(&state, "ws_i");
    let to = space_rect(&state, "ws_s");
    assert!(mouse(&mut state, DOWN, from.x + 3, from.y).is_empty());
    assert!(mouse(&mut state, DRAG, to.x + 3, to.y).is_empty());
    let released = mouse(&mut state, UP, to.x + 3, to.y);
    assert_eq!(released.len(), 1, "got {released:?}");
    assert_eq!(
        token_patch(&released[0]),
        (
            "ws_i",
            vec![("ring_group", None), ("ring_group_note", None)]
        )
    );
}

#[test]
fn drop_indicator_highlights_the_header_of_the_group_that_will_receive_the_space() {
    let mut state = shell(&Config::default(), two_group_spaces());
    let frame = state.compose(106, 40).expect("frame");
    let header = header_row(&state, Panel::Spaces, Some("billing"));
    let cell = |frame: &FrameData| {
        frame.cells[header.y as usize * frame.width as usize + header.x as usize + 3].clone()
    };
    let resting = cell(&frame);
    let from = space_rect(&state, "ws_t");
    let to = space_rect(&state, "ws_r");
    mouse(&mut state, DOWN, from.x + 3, from.y);
    mouse(&mut state, DRAG, to.x + 3, to.y);
    let frame = state.compose(106, 40).expect("frame");
    let dragging = cell(&frame);
    assert_eq!(
        dragging.symbol, resting.symbol,
        "the header text stays readable"
    );
    assert_ne!(
        dragging.bg, resting.bg,
        "the receiving header is highlighted"
    );
}

#[test]
fn header_at_or_above_picks_the_nearest_header_of_the_same_panel() {
    use super::super::ring_groups::{group_id, header_at_or_above};
    let hit = |panel, name: Option<&str>, y| RingHeaderHit {
        panel,
        id: group_id(name),
        label: name.unwrap_or("ungrouped").to_string(),
        note: None,
        area: Rect::new(0, y, 20, 1),
        collapsed: false,
    };
    let hits = [
        hit(Panel::Spaces, Some("alpha"), 2),
        hit(Panel::Spaces, None, 6),
        hit(Panel::Agents, Some("beta"), 4),
    ];
    assert_eq!(
        header_at_or_above(&hits, Panel::Spaces, 5).map(|hit| hit.id.clone()),
        Some(group_id(Some("alpha")))
    );
    assert_eq!(
        header_at_or_above(&hits, Panel::Spaces, 6).map(|hit| hit.id.clone()),
        Some(GroupId::Ungrouped)
    );
    assert_eq!(
        header_at_or_above(&hits, Panel::Agents, 9).map(|hit| hit.id.clone()),
        Some(group_id(Some("beta")))
    );
    assert!(header_at_or_above(&hits, Panel::Spaces, 1).is_none());
}

// ---- right-click menu and group editor ----

const RIGHT: MouseEventKind = MouseEventKind::Down(MouseButton::Right);

fn menu_labels(state: &ClientShellState) -> Vec<String> {
    match state.overlay.as_ref() {
        Some(ClientShellOverlay::ContextMenu(menu)) => menu
            .items()
            .iter()
            .map(|item| item.label.to_string())
            .collect(),
        _ => Vec::new(),
    }
}

fn choose(state: &mut ClientShellState, label: &str) -> Vec<Method> {
    let index = menu_labels(state)
        .iter()
        .position(|item| item == label)
        .unwrap_or_else(|| panic!("no menu item {label:?} in {:?}", menu_labels(state)));
    let mut outcome = ClientShellInput::default();
    state.activate_context_menu_item(index, &mut outcome);
    methods(&outcome)
}

fn methods(outcome: &ClientShellInput) -> Vec<Method> {
    outcome
        .actions
        .iter()
        .filter_map(|action| match action {
            ClientShellAction::Endpoint { request, .. } => Some(request.method.clone()),
            _ => None,
        })
        .collect()
}

/// Type `text` into the open group editor box and press Enter.
fn submit_group_editor(state: &mut ClientShellState, text: &str) -> Vec<Method> {
    match state.overlay.as_mut() {
        Some(ClientShellOverlay::Rename(rename)) => {
            assert_eq!(rename.title, "group: name | description");
            rename.input = TextEditor::new(text, false);
        }
        _ => panic!("the group editor is not open"),
    }
    let mut outcome = ClientShellInput::default();
    state.save_rename_overlay(&mut outcome);
    assert!(state.overlay.is_none(), "the editor closes on submit");
    methods(&outcome)
}

fn editor_text(state: &ClientShellState) -> String {
    match state.overlay.as_ref() {
        Some(ClientShellOverlay::Rename(rename)) => rename.input.trim().to_string(),
        _ => panic!("the group editor is not open"),
    }
}

#[test]
fn space_menu_lists_every_group_then_new_and_remove() {
    let mut state = shell(&Config::default(), two_group_spaces());
    state.compose(106, 40).expect("frame");
    let row = space_rect(&state, "ws_r");
    mouse(&mut state, RIGHT, row.x + 3, row.y);
    assert_eq!(
        menu_labels(&state),
        [
            "Rename",
            "Close",
            "✓ In billing",
            "Move to infra",
            "New group...",
            "Remove from group",
            "Tags..."
        ]
    );
}

#[test]
fn agent_row_right_click_opens_the_group_items() {
    let mut state = agent_shell(Spaces, grouped_agents());
    state.compose(106, 40).expect("frame");
    let row = agent_rect(&state, "a2");
    mouse(&mut state, RIGHT, row.x + 3, row.y);
    assert_eq!(
        menu_labels(&state),
        [
            "✓ In alpha",
            "Move to beta",
            "New group...",
            "Remove from group",
            "Tags..."
        ]
    );
}

#[test]
fn ungrouped_row_has_no_remove_entry() {
    let mut state = agent_shell(Spaces, grouped_agents());
    state.compose(106, 40).expect("frame");
    let row = agent_rect(&state, "u1");
    mouse(&mut state, RIGHT, row.x + 3, row.y);
    assert_eq!(
        menu_labels(&state),
        ["Move to alpha", "Move to beta", "New group...", "Tags..."]
    );
}

#[test]
fn move_to_group_takes_on_the_groups_description() {
    let mut state = agent_shell(Spaces, grouped_agents());
    state.compose(106, 40).expect("frame");
    let row = agent_rect(&state, "u1");
    mouse(&mut state, RIGHT, row.x + 3, row.y);
    let sent = choose(&mut state, "Move to beta");
    assert_eq!(sent.len(), 1);
    assert_eq!(
        token_patch(&sent[0]),
        (
            "u1",
            vec![
                ("ring_group", Some("beta")),
                ("ring_group_note", Some("beta things"))
            ]
        )
    );

    state.compose(106, 40).expect("frame");
    let row = agent_rect(&state, "b1");
    mouse(&mut state, RIGHT, row.x + 3, row.y);
    let sent = choose(&mut state, "Remove from group");
    assert_eq!(
        token_patch(&sent[0]),
        ("b1", vec![("ring_group", None), ("ring_group_note", None)])
    );
}

#[test]
fn header_right_click_offers_edit_group() {
    let mut state = shell(&Config::default(), two_group_spaces());
    state.compose(106, 40).expect("frame");
    let header = header_row(&state, Panel::Spaces, Some("billing"));
    mouse(&mut state, RIGHT, header.x + 3, header.y);
    assert_eq!(menu_labels(&state), ["Edit group..."]);
    state.overlay = None;

    let header = header_row(&state, Panel::Spaces, None);
    mouse(&mut state, RIGHT, header.x + 3, header.y);
    assert!(state.overlay.is_none(), "the ungrouped header has no menu");
}

#[test]
fn parse_group_editor_line_splits_name_and_description() {
    use super::super::ring_groups::parse_group_editor_line;
    assert_eq!(
        parse_group_editor_line("billing | Q4 rework"),
        Some(("billing".to_string(), Some("Q4 rework".to_string())))
    );
    assert_eq!(
        parse_group_editor_line("billing"),
        Some(("billing".to_string(), None))
    );
    assert_eq!(
        parse_group_editor_line("a | b | c"),
        Some(("a".to_string(), Some("b | c".to_string())))
    );
    assert_eq!(parse_group_editor_line("  |  note"), None);
    assert_eq!(parse_group_editor_line(""), None);
    assert_eq!(parse_group_editor_line("ungrouped | x"), None);
}

#[test]
fn new_group_submits_group_and_note_and_starts_open() {
    let mut state = agent_shell(Spaces, grouped_agents());
    // A group of this name was collapsed long ago and no longer exists.
    state.collapsed_groups.insert("ring-agents:later".into());
    state.compose(106, 40).expect("frame");
    let row = agent_rect(&state, "u1");
    mouse(&mut state, RIGHT, row.x + 3, row.y);
    assert!(choose(&mut state, "New group...").is_empty());
    assert_eq!(editor_text(&state), "");
    let sent = submit_group_editor(&mut state, "later | parked ideas");
    assert_eq!(sent.len(), 1);
    assert_eq!(
        token_patch(&sent[0]),
        (
            "u1",
            vec![
                ("ring_group", Some("later")),
                ("ring_group_note", Some("parked ideas"))
            ]
        )
    );
    assert!(!state.collapsed_groups.contains("ring-agents:later"));
}

#[test]
fn empty_or_reserved_group_name_changes_nothing() {
    for text in ["", "   ", "Ungrouped", " | only a note"] {
        let mut state = agent_shell(Spaces, grouped_agents());
        state.compose(106, 40).expect("frame");
        let row = agent_rect(&state, "a2");
        mouse(&mut state, RIGHT, row.x + 3, row.y);
        choose(&mut state, "New group...");
        assert!(
            submit_group_editor(&mut state, text).is_empty(),
            "{text:?} must not change the group"
        );
    }
}

#[test]
fn edit_group_renames_and_redescribes_every_member() {
    let mut state = agent_shell(Spaces, grouped_agents());
    state.compose(106, 40).expect("frame");
    let header = header_row(&state, Panel::Agents, Some("alpha"));
    mouse(&mut state, RIGHT, header.x + 3, header.y);
    assert!(choose(&mut state, "Edit group...").is_empty());
    assert_eq!(editor_text(&state), "alpha");
    let sent = submit_group_editor(&mut state, "apex | new note");
    let mut patches: Vec<_> = sent.iter().map(token_patch).collect();
    patches.sort();
    let expected = vec![
        ("ring_group", Some("apex")),
        ("ring_group_note", Some("new note")),
    ];
    assert_eq!(patches, vec![("a1", expected.clone()), ("a2", expected)]);

    // A group that has a description opens pre-filled with it.
    state.compose(106, 40).expect("frame");
    let header = header_row(&state, Panel::Agents, Some("beta"));
    mouse(&mut state, RIGHT, header.x + 3, header.y);
    choose(&mut state, "Edit group...");
    assert_eq!(editor_text(&state), "beta | beta things");
}

#[test]
fn menu_with_more_items_than_rows_scrolls_and_keeps_new_group_reachable() {
    let mut agents = vec![agent("u1", "free", &[], AgentStatus::Idle, 0, true)];
    for n in 0..30 {
        let group = format!("group-{n:02}");
        agents.push(agent(
            &format!("p{n}"),
            &format!("agent-{n}"),
            &[("ring_group", group.as_str())],
            AgentStatus::Idle,
            n + 1,
            false,
        ));
    }
    let mut state = agent_shell(Spaces, agents);
    state.collapsed_groups = (0..30)
        .map(|n| format!("ring-agents:group-{n:02}"))
        .collect();
    // A tall window to reach the ungrouped row, then a short one for the menu itself.
    state.compose(106, 80).expect("frame");
    let row = agent_rect(&state, "u1");
    mouse(&mut state, RIGHT, row.x + 3, row.y);
    let labels = menu_labels(&state);
    assert_eq!(labels.len(), 32, "30 groups, New group... and Tags...");
    state.compose(106, 24).expect("frame");
    let drawn = state.hits.context_menu_rows.len();
    assert!(drawn <= 22, "the menu fits the 24-row screen, drew {drawn}");
    assert!(!state
        .hits
        .context_menu_rows
        .iter()
        .any(|(_, index)| *index == 30));

    for _ in 0..30 {
        state.move_context_menu_selection(1);
        state.compose(106, 24).expect("frame");
    }
    assert!(
        state
            .hits
            .context_menu_rows
            .iter()
            .any(|(_, index)| *index == 30),
        "the last item scrolled into view"
    );
    let text = frame_rows(&state.compose(106, 24).expect("frame")).join("\n");
    assert!(text.contains("New group..."));
    let mut outcome = ClientShellInput::default();
    state.activate_context_menu_item(30, &mut outcome);
    assert!(matches!(state.overlay, Some(ClientShellOverlay::Rename(_))));
}

// ---- keyboard toggle and hint line ----

#[test]
fn ring_group_toggle_keys_have_free_default_bindings() {
    let keys = Config::default().keys;
    assert_eq!(
        keys.ring_toggle_group,
        crate::config::BindingConfig::one("prefix+m")
    );
    assert_eq!(
        keys.ring_toggle_all_groups,
        crate::config::BindingConfig::one("prefix+shift+m")
    );
}

#[test]
fn toggle_group_collapses_the_focused_spaces_group_and_reopens_it() {
    let mut spaces = billing_spaces();
    spaces[0].focused = false;
    spaces[1].focused = true; // invoices, in billing
    let mut state = shell(&Config::default(), spaces);
    state.compose(106, 30).expect("frame");
    let mut outcome = ClientShellInput::default();
    state.ring_toggle_groups(false, &mut outcome);
    assert!(state.collapsed_groups.contains("ring:billing"));
    assert!(outcome.repaint);
    state.ring_toggle_groups(false, &mut outcome);
    assert!(!state.collapsed_groups.contains("ring:billing"));
}

#[test]
fn toggle_all_groups_opens_everything_if_anything_is_collapsed_else_collapses_all() {
    let mut state = shell(&Config::default(), two_group_spaces());
    let mut projected = (**state.snapshot.as_ref().expect("snapshot")).clone();
    projected.agents = grouped_agents();
    state.set_snapshot(Box::new(projected));
    state.compose(106, 40).expect("frame");
    let mut outcome = ClientShellInput::default();
    state.ring_toggle_groups(true, &mut outcome);
    let mut keys: Vec<_> = state.collapsed_groups.iter().cloned().collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "ring-agents:alpha",
            "ring-agents:beta",
            "ring-agents:ungrouped",
            "ring:billing",
            "ring:infra",
            "ring:ungrouped"
        ]
    );
    state.collapsed_groups.remove("ring:infra");
    state.collapsed_groups.insert("worktree-key".into());
    state.ring_toggle_groups(true, &mut outcome);
    let keys: Vec<_> = state.collapsed_groups.iter().cloned().collect();
    assert_eq!(keys, ["worktree-key"], "only Ring's keys are cleared");
}

#[test]
fn groups_can_be_reopened_with_mouse_capture_off() {
    let mut config = Config::default();
    config.ui.mouse_capture = false;
    let mut spaces = billing_spaces();
    spaces[0].focused = false;
    spaces[1].focused = true;
    let mut state = shell(&config, spaces);
    state.collapsed_groups.insert("ring:billing".into());
    state.compose(106, 30).expect("frame");
    let mut outcome = ClientShellInput::default();
    state.ring_toggle_groups(false, &mut outcome);
    assert!(!state.collapsed_groups.contains("ring:billing"));
}

#[test]
fn hint_line_draws_at_the_sidebar_bottom_only_when_configured() {
    let hint = "^b n next · l last · s search · f find";
    let mut config = Config::default();
    config.ui.ring_hint = hint.into();
    config.ui.sidebar_max_width = 60;
    let mut state = shell(&config, billing_spaces());
    state.sidebar_width = 60;
    let frame = state.compose(140, 30).expect("frame");
    let rows = frame_rows(&frame);
    let last: String = rows[29].chars().take(58).collect();
    assert!(last.contains(hint), "last sidebar row: {last:?}");
    let (x, y) = cell_symbol_position(&frame, Rect::new(0, 29, 58, 1), "^b");
    let cell = &frame.cells[y as usize * frame.width as usize + x as usize];
    assert!(Modifier::from_bits_truncate(cell.modifier).contains(Modifier::DIM));

    // A narrow sidebar cuts the hint with an ellipsis and keeps the collapse toggle.
    state.sidebar_width = 26;
    let frame = state.compose(140, 30).expect("frame");
    let last: String = frame_rows(&frame)[29].chars().take(26).collect();
    assert!(last.contains('…') && last.contains('«'), "row: {last:?}");

    let mut plain = shell(&Config::default(), billing_spaces());
    let frame = plain.compose(140, 30).expect("frame");
    let last: String = frame_rows(&frame)[29].chars().take(26).collect();
    assert_eq!(last.trim().trim_end_matches('│'), "«");
}

/// The sidebar's last row for these spaces, a 60-column sidebar, and this hint.
fn hint_row(
    spaces: Vec<ClientShellWorkspace>,
    hint: &str,
    width: u16,
) -> (String, crate::client::frame_output::ComposedFrame) {
    let mut config = Config::default();
    config.ui.ring_hint = hint.into();
    config.ui.sidebar_max_width = 60;
    let mut state = shell(&config, spaces);
    state.sidebar_width = width;
    let frame = state.compose(140, 30).expect("frame");
    let row: String = frame_rows(&frame)[29]
        .chars()
        .take(width as usize - 2)
        .collect();
    (row, frame)
}

fn spaces_with_notice(notice: &str) -> Vec<ClientShellWorkspace> {
    vec![
        space("ws_s", "scratch", &[], AgentStatus::Idle, true),
        space(
            "ws_i",
            "invoices",
            &[("ring_notice", notice)],
            AgentStatus::Idle,
            false,
        ),
        space(
            "ws_r",
            "refunds",
            &[("ring_notice", "ignored")],
            AgentStatus::Idle,
            false,
        ),
    ]
}

#[test]
fn the_hint_row_shows_a_notice_first() {
    let (row, _) = hint_row(spaces_with_notice("3 to sweep"), "^b n next", 60);
    assert!(row.starts_with(" 3 to sweep · ^b n next"), "{row:?}");
    assert!(!row.contains("ignored"), "{row:?}");
}

#[test]
fn the_notice_is_brighter_than_the_hint() {
    let (_, frame) = hint_row(spaces_with_notice("3 to sweep"), "^b n next", 60);
    let cell = |needle: &str| {
        let (x, y) = cell_symbol_position(&frame, Rect::new(0, 29, 58, 1), needle);
        frame.cells[y as usize * frame.width as usize + x as usize].clone()
    };
    let (notice, hint) = (cell("3"), cell("^b"));
    assert!(!Modifier::from_bits_truncate(notice.modifier).contains(Modifier::DIM));
    assert!(Modifier::from_bits_truncate(hint.modifier).contains(Modifier::DIM));
    assert_ne!(notice.fg, hint.fg);
}

#[test]
fn no_notice_leaves_the_hint_as_it_was() {
    let mut blank = billing_spaces();
    blank[1].tokens.push(("ring_notice".into(), "  ".into()));
    let (with_empty, _) = hint_row(blank, "^b n next", 60);
    let (without, _) = hint_row(billing_spaces(), "^b n next", 60);
    assert_eq!(with_empty, without);
    assert!(without.starts_with(" ^b n next"), "{without:?}");
}

#[test]
fn a_notice_shows_without_a_hint() {
    let (row, _) = hint_row(spaces_with_notice("3 to sweep"), "", 60);
    assert!(row.starts_with(" 3 to sweep"), "{row:?}");
    assert!(!row.contains('·'), "{row:?}");
}

#[test]
fn a_long_notice_and_hint_are_cut_to_the_width() {
    let hint = "^b n next · c card · s search";
    let (row, frame) = hint_row(spaces_with_notice("12 to sweep"), hint, 26);
    assert!(row.starts_with(" 12 to sweep · "), "{row:?}");
    let whole: String = frame_rows(&frame)[29].chars().take(26).collect();
    // The hint is cut, the collapse toggle stays, and nothing runs past the sidebar.
    assert!(whole.contains('…') && whole.contains('«'), "{whole:?}");
    assert!(!whole.contains("search"), "{whole:?}");
}

// ---- found by the whole-branch review ----

#[test]
fn a_lost_release_cannot_regroup_through_a_menu() {
    let mut state = agent_shell(Spaces, grouped_agents());
    state.compose(106, 40).expect("frame");
    let pressed = agent_rect(&state, "a2");
    assert!(mouse(&mut state, DOWN, pressed.x + 3, pressed.y).is_empty());
    // No release arrives. The next thing that happens is a right-click on another agent.
    let other = agent_rect(&state, "b1");
    assert!(mouse(&mut state, RIGHT, other.x + 3, other.y).is_empty());
    state.compose(106, 40).expect("frame");
    let index = menu_labels(&state)
        .iter()
        .position(|label| label == "✓ In beta")
        .expect("menu item");
    let (row, _) = *state
        .hits
        .context_menu_rows
        .iter()
        .find(|(_, item)| *item == index)
        .expect("menu row drawn");
    assert!(mouse(&mut state, DOWN, row.x + 1, row.y).is_empty());
    assert!(
        mouse(&mut state, UP, row.x + 1, row.y).is_empty(),
        "the stale press must not regroup a2"
    );
}

#[test]
fn releasing_an_agent_drag_below_the_list_does_nothing() {
    let mut state = agent_shell(Spaces, grouped_agents());
    state.compose(106, 40).expect("frame");
    let from = agent_rect(&state, "b1");
    let body = state.hits.agent_body;
    assert!(mouse(&mut state, DOWN, from.x + 3, from.y).is_empty());
    assert!(
        mouse(&mut state, UP, body.x + 3, body.bottom() - 2).is_empty(),
        "blank space below the list is not a drop target"
    );
}

#[test]
fn navigate_mode_walks_spaces_in_display_order() {
    // Snapshot order interleaves the groups, so display order and stock order differ.
    let mut state = shell(
        &Config::default(),
        vec![
            space(
                "ws_i",
                "invoices",
                &[("ring_group", "billing")],
                AgentStatus::Idle,
                true,
            ),
            space("ws_s", "scratch", &[], AgentStatus::Idle, false),
            space(
                "ws_t",
                "tools",
                &[("ring_group", "infra")],
                AgentStatus::Idle,
                false,
            ),
            space(
                "ws_r",
                "refunds",
                &[("ring_group", "billing")],
                AgentStatus::Idle,
                false,
            ),
        ],
    );
    state.compose(106, 40).expect("frame");
    let mut walked = Vec::new();
    for _ in 0..4 {
        state.move_navigate_workspace(1);
        walked.push(
            state
                .navigate_workspace_id
                .as_ref()
                .expect("a selected space")
                .workspace_id
                .clone(),
        );
    }
    // The sidebar draws billing (invoices, refunds), infra (tools), then ungrouped (scratch).
    let display = ["ws_i", "ws_r", "ws_t", "ws_s"];
    let start = display
        .iter()
        .position(|id| *id == walked[0])
        .expect("known space");
    let expected: Vec<_> = (0..4).map(|n| display[(start + n) % 4]).collect();
    assert_eq!(walked, expected);
}

#[test]
fn dropping_a_space_just_below_its_group_moves_it_to_the_end_of_that_group() {
    let mut state = shell(&Config::default(), two_group_spaces());
    state.compose(106, 40).expect("frame");
    let from = space_rect(&state, "ws_i");
    // The row right under billing's last space is infra's header.
    let below = header_row(&state, Panel::Spaces, Some("infra"));
    assert!(mouse(&mut state, DOWN, from.x + 3, from.y).is_empty());
    assert!(mouse(&mut state, DRAG, below.x + 3, below.y).is_empty());
    // The drag shows herdr's insert line there (a reorder), not a lit header (a group change).
    let frame = state.compose(106, 40).expect("frame");
    let cell = &frame.cells[below.y as usize * frame.width as usize + below.x as usize + 3];
    assert_eq!(
        cell.symbol, "─",
        "an insert line marks the end of the group"
    );
    let released = mouse(&mut state, UP, below.x + 3, below.y);
    assert!(
        matches!(&released[..], [Method::WorkspaceMove(params)] if params.workspace_id == "ws_i"),
        "got {released:?}"
    );
    state.compose(106, 40).expect("frame");

    // From another group, the same header row still means "join this group".
    let from = space_rect(&state, "ws_s");
    let billing = header_row(&state, Panel::Spaces, Some("billing"));
    mouse(&mut state, DOWN, from.x + 3, from.y);
    mouse(&mut state, DRAG, billing.x + 3, billing.y);
    let released = mouse(&mut state, UP, billing.x + 3, billing.y);
    assert_eq!(released.len(), 1, "got {released:?}");
    assert_eq!(token_patch(&released[0]).0, "ws_s");
}

#[test]
fn collapsed_icon_sidebar_keeps_stock_agent_and_space_order() {
    use crate::input::KeybindAction;
    let mut state = shell(&Config::default(), two_group_spaces());
    let mut projected = (**state.snapshot.as_ref().expect("snapshot")).clone();
    projected.agents = vec![
        agent("u1", "free", &[], AgentStatus::Idle, 1, true),
        agent(
            "z1",
            "zed",
            &[("ring_group", "zeta")],
            AgentStatus::Idle,
            2,
            false,
        ),
        agent(
            "a1",
            "ay",
            &[("ring_group", "alpha")],
            AgentStatus::Idle,
            3,
            false,
        ),
    ];
    state.set_snapshot(Box::new(projected));
    state.config.agent_panel_sort = Spaces;
    state.sidebar_collapsed = true;
    state.compose(106, 40).expect("frame");
    // The icon sidebar numbers agents and spaces in stock order, so the keys must agree.
    let method = state.endpoint_method_for_action(KeybindAction::FocusAgent(0));
    assert!(matches!(
        method,
        Some(Method::PaneFocus(target)) if target.pane_id == "u1"
    ));
    let snapshot = state.snapshot.as_deref().expect("snapshot");
    let order: Vec<_> = state
        .navigation_workspace_entries(snapshot)
        .iter()
        .map(|entry| snapshot.workspaces[entry.index].workspace_id.as_str())
        .collect();
    assert_eq!(order, ["ws_s", "ws_i", "ws_r", "ws_t"]);
    let mut outcome = ClientShellInput::default();
    state.ring_toggle_groups(true, &mut outcome);
    assert!(
        state.collapsed_groups.is_empty(),
        "group keys do nothing while no groups are drawn"
    );
}

// ---- groups must look different from the rows inside them ----

#[test]
fn grouped_rows_sit_under_a_guide_line_and_group_names_use_the_accent_colour() {
    let mut state = shell(&Config::default(), billing_spaces());
    let frame = state.compose(106, 30).expect("frame");
    let rows = space_rows(&state, &frame);
    let header = position(&rows, "▾ billing");
    assert!(
        rows[header].starts_with(" ▾ ● billing  2"),
        "header: {:?}",
        rows[header]
    );
    // Every row of a group hangs off a vertical line under the header's arrow.
    assert!(
        rows[header + 1].starts_with(" │ "),
        "row: {:?}",
        rows[header + 1]
    );
    assert!(rows[header + 1].contains("invoices"));
    assert!(
        rows[header + 2].starts_with(" │ "),
        "row: {:?}",
        rows[header + 2]
    );
    let ungrouped = position(&rows, "▾ ---");
    assert!(rows[ungrouped + 1].starts_with(" │ ") && rows[ungrouped + 1].contains("scratch"));

    let body = state.hits.workspace_body;
    let fg = |needle: &str| {
        let (x, y) = cell_symbol_position(&frame, body, needle);
        frame.cells[y as usize * frame.width as usize + x as usize].fg
    };
    // Every group's title is accent-coloured, the default group's too; a space's name is not.
    assert_ne!(fg("billing"), fg("invoices"));
    assert_eq!(fg("billing"), fg("---"));
    assert_ne!(
        fg("│"),
        fg("invoices"),
        "the guide line is dimmer than the names"
    );

    // A description hangs off the same line.
    let mut spaces = billing_spaces();
    spaces[1]
        .tokens
        .push(("ring_group_note".into(), "Q4 rework".into()));
    let mut state = shell(&Config::default(), spaces);
    let frame = state.compose(106, 30).expect("frame");
    let rows = space_rows(&state, &frame);
    assert_eq!(rows[position(&rows, "▾ billing") + 1], " │ Q4 rework");

    // Agents get the same treatment.
    let mut state = agent_shell(Spaces, grouped_agents());
    let frame = state.compose(106, 40).expect("frame");
    let rows = agent_rows_text(&state, &frame);
    let header = position(&rows, "▾ alpha");
    assert!(rows[header + 1].starts_with(" │ ") && rows[header + 1].contains("a-one"));
    let note = position(&rows, "beta things");
    assert!(rows[note].starts_with(" │ "));
}

#[test]
fn ungrouped_sidebars_have_no_guide_line() {
    let mut state = shell(
        &Config::default(),
        vec![space("ws_a", "alpha", &[], AgentStatus::Idle, true)],
    );
    let frame = state.compose(106, 30).expect("frame");
    assert!(space_rows(&state, &frame)
        .iter()
        .all(|row| !row.contains('│')));
}

// ---- tags ----

const TAGS: &str = "ring_taglist";

fn cell_bg(frame: &FrameData, area: Rect, needle: &str) -> u32 {
    let (x, y) = cell_symbol_position(frame, area, needle);
    frame.cells[y as usize * frame.width as usize + x as usize].bg
}

#[test]
fn tags_are_coloured_chips_and_one_tag_has_one_colour_in_both_panels() {
    let spaces = vec![
        space(
            "ws_a",
            "alpha",
            &[(TAGS, "api#1,urgent#0")],
            AgentStatus::Idle,
            true,
        ),
        space("ws_b", "beta", &[(TAGS, "api#1")], AgentStatus::Idle, false),
        space("ws_c", "gamma", &[], AgentStatus::Idle, false),
    ];
    let mut state = shell(&Config::default(), spaces);
    let frame = state.compose(106, 30).expect("frame");
    let rows = space_rows(&state, &frame);
    // The chips sit at the right end of the row; a row with no tags is as it was.
    let alpha = position(&rows, "alpha");
    // Each chip is a pill: a round cap, the name, a round cap.
    assert!(
        rows[alpha]
            .trim_end()
            .ends_with("\u{e0b6}api\u{e0b4}\u{e0b6}urgent\u{e0b4}"),
        "{rows:?}"
    );
    assert!(rows[position(&rows, "beta")]
        .trim_end()
        .ends_with("\u{e0b6}api\u{e0b4}"));
    assert!(rows[position(&rows, "gamma")].trim_end().ends_with("gamma"));
    let body = state.hits.workspace_body;
    let row = |id: &str| space_rect(&state, id);
    let api_a = cell_bg(&frame, row("ws_a"), "api");
    let api_b = cell_bg(&frame, row("ws_b"), "api");
    let urgent = cell_bg(&frame, row("ws_a"), "urgent");
    assert_eq!(api_a, api_b, "one tag, one colour");
    assert_ne!(api_a, urgent, "two tags, two colours");
    assert_ne!(
        api_a,
        cell_bg(&frame, body, "gamma"),
        "a chip has its own background"
    );
    // A cap is drawn in the chip's colour on the row's own background, so the ends look round.
    let (x, y) = cell_symbol_position(&frame, row("ws_b"), "\u{e0b6}");
    let cap = &frame.cells[y as usize * frame.width as usize + x as usize];
    assert_eq!(cap.fg, api_b);
    assert_ne!(cap.bg, api_b);

    // The agents panel draws the same tag in the same colour.
    let mut agents = agent_shell(
        Spaces,
        vec![agent(
            "p1",
            "one",
            &[(TAGS, "api#1")],
            AgentStatus::Idle,
            1,
            true,
        )],
    );
    let frame = agents.compose(106, 30).expect("frame");
    let rows = agent_rows_text(&agents, &frame);
    assert!(
        rows[0].trim_end().ends_with("\u{e0b6}api\u{e0b4}"),
        "{rows:?}"
    );
    assert_eq!(cell_bg(&frame, agent_rect(&agents, "p1"), "api"), api_a);
}

#[test]
fn tags_that_do_not_fit_are_counted_and_leave_room_for_the_name() {
    let many = "one#0,two#1,three#2,four#3,five#4,six#5,seven#6";
    let spaces = vec![space(
        "ws_a",
        "alpha",
        &[(TAGS, many)],
        AgentStatus::Idle,
        true,
    )];
    let mut state = shell(&Config::default(), spaces);
    let frame = state.compose(106, 30).expect("frame");
    let rows = space_rows(&state, &frame);
    let row = rows[position(&rows, "alpha")].trim_end().to_string();
    assert!(row.contains("alpha") && row.contains("one"), "{row:?}");
    // The last thing on the row is the count of the tags left out.
    let count: usize = row.rsplit_once(" +").expect("a count").1.parse().unwrap();
    assert!((3..=6).contains(&count), "{row:?}");
    let pills = row.split_once("alpha").unwrap().1.trim_start();
    assert!(
        pills.chars().count() <= row.chars().count() * 3 / 5 + 1,
        "{row:?}"
    );
}

/// Type `text` into the open tags box and press Enter.
fn submit_tags_editor(state: &mut ClientShellState, text: &str) -> Vec<Method> {
    match state.overlay.as_mut() {
        Some(ClientShellOverlay::Rename(rename)) => {
            assert_eq!(rename.title, "tags, with commas between");
            rename.input = TextEditor::new(text, false);
        }
        _ => panic!("the tags editor is not open"),
    }
    let mut outcome = ClientShellInput::default();
    state.save_rename_overlay(&mut outcome);
    assert!(state.overlay.is_none(), "the editor closes on submit");
    methods(&outcome)
}

#[test]
fn the_tags_box_shows_the_rows_tags_and_sends_what_was_typed() {
    let mut state = agent_shell(
        Spaces,
        vec![agent(
            "p1",
            "one",
            &[(TAGS, "api#4,urgent#0")],
            AgentStatus::Idle,
            1,
            true,
        )],
    );
    state.compose(106, 40).expect("frame");
    let row = agent_rect(&state, "p1");
    mouse(&mut state, RIGHT, row.x + 3, row.y);
    assert!(choose(&mut state, "Tags...").is_empty());
    assert_eq!(editor_text(&state), "api, urgent");
    // A tag that stays keeps its colour; a new one has none yet: Ring's daemon gives it one.
    let sent = submit_tags_editor(&mut state, " API ,  new one,,api ");
    assert_eq!(sent.len(), 1);
    assert_eq!(
        token_patch(&sent[0]),
        ("p1", vec![(TAGS, Some("API#4,new one"))])
    );

    // An empty box takes the tags away. A space works the same way.
    let spaces = vec![space(
        "ws_a",
        "alpha",
        &[(TAGS, "api#1")],
        AgentStatus::Idle,
        true,
    )];
    let mut state = shell(&Config::default(), spaces);
    state.compose(106, 40).expect("frame");
    let row = space_rect(&state, "ws_a");
    mouse(&mut state, RIGHT, row.x + 3, row.y);
    choose(&mut state, "Tags...");
    let sent = submit_tags_editor(&mut state, "  ");
    assert_eq!(token_patch(&sent[0]), ("ws_a", vec![(TAGS, None)]));
}

#[test]
fn a_tags_colour_is_picked_from_a_list_of_swatches() {
    let mut state = agent_shell(
        Spaces,
        vec![agent(
            "p1",
            "one",
            &[(TAGS, "api#4,urgent#0")],
            AgentStatus::Idle,
            1,
            true,
        )],
    );
    state.compose(106, 40).expect("frame");
    let row = agent_rect(&state, "p1");
    mouse(&mut state, RIGHT, row.x + 3, row.y);
    let labels = menu_labels(&state);
    assert!(
        labels.contains(&"Colour of api...".to_string()),
        "{labels:?}"
    );
    assert!(
        labels.contains(&"Colour of urgent...".to_string()),
        "{labels:?}"
    );
    // Choosing a tag opens the colours: twelve, the tag's own one ticked.
    assert!(choose(&mut state, "Colour of api...").is_empty());
    let colours = menu_labels(&state);
    assert_eq!(colours.len(), 12, "{colours:?}");
    assert_eq!(
        colours
            .iter()
            .filter(|label| label.starts_with('✓'))
            .count(),
        1
    );
    assert!(colours[4].starts_with('✓'), "{colours:?}");
    // Each colour is drawn in itself.
    let frame = state.compose(106, 40).expect("frame");
    let swatches: std::collections::HashSet<u32> = (0..12)
        .map(|n| {
            let name = colours[n].trim_start_matches(['✓', ' ', '■']).to_string();
            let (x, y) = cell_symbol_position(&frame, Rect::new(0, 0, 106, 40), &name);
            frame.cells[y as usize * frame.width as usize + x as usize - 2].fg
        })
        .collect();
    assert_eq!(swatches.len(), 12, "twelve different colours");
    // The pick is sent as that tag's colour; the other tag is left as it is.
    let label = colours[7].clone();
    let sent = choose(&mut state, &label);
    assert_eq!(
        token_patch(&sent[0]),
        ("p1", vec![(TAGS, Some("api#7,urgent#0"))])
    );
    assert!(state.overlay.is_none());
}

#[test]
fn a_name_the_tags_cut_ends_in_an_ellipsis() {
    let spaces = vec![
        space(
            "ws_a",
            "a very long name for a space that is cut",
            &[(TAGS, "api#1,ui#0")],
            AgentStatus::Idle,
            true,
        ),
        space(
            "ws_b",
            "short",
            &[(TAGS, "api#1")],
            AgentStatus::Idle,
            false,
        ),
    ];
    let mut state = shell(&Config::default(), spaces);
    let frame = state.compose(106, 30).expect("frame");
    let rows = space_rows(&state, &frame);
    let long = rows[position(&rows, "a very")].trim_end().to_string();
    assert!(
        long.ends_with("… \u{e0b6}api\u{e0b4}\u{e0b6}ui\u{e0b4}"),
        "{long:?}"
    );
    let short = rows[position(&rows, "short")].trim_end().to_string();
    assert!(!short.contains('…'), "{short:?}");
}

/// The names the open tags box offers, in order.
fn offered(state: &ClientShellState) -> Vec<String> {
    match state.overlay.as_ref() {
        Some(ClientShellOverlay::Rename(rename)) => super::super::ring_tags::suggestions(rename)
            .into_iter()
            .map(|(name, _)| name)
            .collect(),
        _ => panic!("the tags editor is not open"),
    }
}

fn type_in_box(state: &mut ClientShellState, text: &str) {
    match state.overlay.as_mut() {
        Some(ClientShellOverlay::Rename(rename)) => rename.input = TextEditor::new(text, false),
        _ => panic!("the tags editor is not open"),
    }
}

fn press(state: &mut ClientShellState, code: KeyCode) {
    state.handle_raw_events(vec![RawInputEvent::Key(crate::input::TerminalKey::new(
        code,
        KeyModifiers::empty(),
    ))]);
}

#[test]
fn the_tags_box_offers_the_tags_in_use_and_narrows_them_as_you_type() {
    let spaces = vec![
        space(
            "ws_a",
            "alpha",
            &[(TAGS, "urgent#0,api#1")],
            AgentStatus::Idle,
            false,
        ),
        space(
            "ws_b",
            "beta",
            &[(TAGS, "backend#2,API#1")],
            AgentStatus::Idle,
            false,
        ),
        space("ws_c", "gamma", &[], AgentStatus::Idle, true),
    ];
    let mut state = shell(&Config::default(), spaces);
    state.compose(106, 40).expect("frame");
    let row = space_rect(&state, "ws_c");
    mouse(&mut state, RIGHT, row.x + 3, row.y);
    choose(&mut state, "Tags...");
    // Every tag some row has, each once, by name.
    assert_eq!(offered(&state), ["api", "backend", "urgent"]);
    let frame = state.compose(106, 40).expect("frame");
    let text = frame_rows(&frame).join("\n");
    assert!(
        text.contains("backend") && text.contains("tab: take"),
        "{text}"
    );

    // Typing narrows the list to the tags that hold what is typed; a start match comes first.
    type_in_box(&mut state, "b");
    assert_eq!(offered(&state), ["backend"]);
    type_in_box(&mut state, "E");
    assert_eq!(offered(&state), ["backend", "urgent"]);
    // Tab takes the marked one, and the box is ready for the next tag.
    press(&mut state, KeyCode::Down);
    press(&mut state, KeyCode::Tab);
    assert_eq!(editor_text(&state), "urgent,");
    // A tag already in the box is not offered again. Only what is after the last comma counts.
    assert_eq!(offered(&state), ["api", "backend"]);
    type_in_box(&mut state, "urgent, ba");
    assert_eq!(offered(&state), ["backend"]);
    press(&mut state, KeyCode::Tab);
    assert_eq!(editor_text(&state), "urgent, backend,");
    // A tag taken from the list comes with its colour.
    let sent = submit_tags_editor(&mut state, "urgent, backend, ");
    assert_eq!(
        token_patch(&sent[0]),
        ("ws_c", vec![(TAGS, Some("urgent#0,backend#2"))])
    );
}

#[test]
fn a_click_on_an_offered_tag_takes_it() {
    let spaces = vec![
        space(
            "ws_a",
            "alpha",
            &[(TAGS, "api#1")],
            AgentStatus::Idle,
            false,
        ),
        space("ws_c", "gamma", &[], AgentStatus::Idle, true),
    ];
    let mut state = shell(&Config::default(), spaces);
    state.compose(106, 40).expect("frame");
    let row = space_rect(&state, "ws_c");
    mouse(&mut state, RIGHT, row.x + 3, row.y);
    choose(&mut state, "Tags...");
    state.compose(106, 40).expect("frame");
    let (rect, _) = state.hits.context_menu_rows[0];
    mouse(&mut state, DOWN, rect.x + 1, rect.y);
    assert_eq!(editor_text(&state), "api,");
    assert!(state.overlay.is_some(), "the box stays open");
}
