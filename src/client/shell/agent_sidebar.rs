// Modified for Ring (https://github.com/nev-dru/ring), 2026. See the README for what changed.
use std::collections::{HashMap, HashSet};

use ratatui::{
    buffer::Buffer,
    layout::Rect,
    style::{Modifier, Style},
    text::Line,
    widgets::{Paragraph, Widget},
};

use super::*;

pub(super) struct AgentRow {
    pub(super) pane_id: String,
    pub(super) status: crate::api::schema::AgentStatus,
    pub(super) focused: bool,
    pub(super) rows: Vec<Vec<crate::ui::ResolvedToken>>,
    /// Ring's current / next / previous marker for this agent, if the brain set one.
    pub(super) mark: Option<ring_groups::Mark>,
}

/// One drawn row of the agents panel when Ring groups are in play.
pub(super) enum AgentPanelRow {
    /// A group header; the index is into the layout's sections.
    Header(usize),
    /// A group's description line.
    Note(usize),
    Agent(AgentRow),
}

/// The agents of one machine bucketed into Ring groups, in the order the panel shows them.
pub(super) fn ring_agent_layout<'a>(
    snapshot: &'a ClientShellSnapshot,
    sort: crate::config::AgentPanelSortConfig,
    collapsed: &HashSet<String>,
) -> (
    ring_groups::Layout,
    Vec<&'a crate::protocol::ClientShellAgent>,
) {
    let agents = ordered_agent_pane_ids(snapshot, sort)
        .iter()
        .filter_map(|pane_id| {
            snapshot
                .agents
                .iter()
                .find(|agent| &agent.pane_id == pane_id)
        })
        .collect::<Vec<_>>();
    let members = agents
        .iter()
        .map(|agent| ring_groups::Member {
            tokens: &agent.tokens,
            status: agent.agent_status,
            focused: agent.focused,
            follows: None,
        })
        .collect::<Vec<_>>();
    (
        ring_groups::layout(ring_groups::Panel::Agents, &members, collapsed),
        agents,
    )
}

/// Every agent in display order, including ones a collapsed group hides. Next/previous-agent and
/// focus-agent-N walk this, so they agree with what the panel shows.
pub(super) fn ring_agent_order(
    snapshot: &ClientShellSnapshot,
    sort: crate::config::AgentPanelSortConfig,
    collapsed: &HashSet<String>,
) -> Vec<String> {
    let (layout, agents) = ring_agent_layout(snapshot, sort, collapsed);
    layout
        .sections
        .iter()
        .flat_map(|section| section.members.iter())
        .map(|member| agents[*member].pane_id.clone())
        .collect()
}

/// The panel row at which `pane_id` is drawn. For an agent hidden in a collapsed group this is
/// the group's header row: once focused, the agent appears right under it.
pub(super) fn ring_agent_scroll_row(
    snapshot: &ClientShellSnapshot,
    sort: crate::config::AgentPanelSortConfig,
    collapsed: &HashSet<String>,
    pane_id: &str,
) -> Option<usize> {
    let (layout, agents) = ring_agent_layout(snapshot, sort, collapsed);
    let mut row = 0;
    for section in &layout.sections {
        let header_row = row;
        if layout.show_headers {
            row += 1 + usize::from(section.note.is_some());
        }
        for member in &section.visible {
            if agents[*member].pane_id == pane_id {
                return Some(row);
            }
            row += 1;
        }
        if section
            .members
            .iter()
            .any(|member| agents[*member].pane_id == pane_id)
        {
            return Some(header_row);
        }
    }
    None
}

pub(super) fn ordered_agent_pane_ids(
    snapshot: &ClientShellSnapshot,
    sort: crate::config::AgentPanelSortConfig,
) -> Vec<String> {
    if snapshot.agent_view_label.is_some() {
        return snapshot
            .agent_order
            .iter()
            .filter(|pane_id| {
                snapshot
                    .agents
                    .iter()
                    .any(|agent| agent.pane_id == pane_id.as_str())
            })
            .cloned()
            .collect();
    }
    let mut agents = snapshot.agents.iter().collect::<Vec<_>>();
    if sort == crate::config::AgentPanelSortConfig::Priority {
        agents.sort_by_key(|agent| {
            (
                std::cmp::Reverse(status_priority(agent.agent_status)),
                std::cmp::Reverse(agent.state_change_seq),
            )
        });
    }
    agents
        .into_iter()
        .map(|agent| agent.pane_id.clone())
        .collect()
}

pub(super) fn render_agent_panel(
    buffer: &mut Buffer,
    area: Rect,
    snapshot: &ClientShellSnapshot,
    config: &ClientShellConfig,
    agent_scroll: &mut usize,
    collapsed: &HashSet<String>,
    hits: &mut ShellHitMap,
) {
    let waiting = snapshot
        .agents
        .iter()
        .filter(|agent| ring_groups::token(&agent.tokens, ring_groups::TOKEN_WAIT).is_some())
        .count();
    let (layout, agents) = ring_agent_layout(snapshot, config.agent_panel_sort, collapsed);
    if !render_agent_panel_header(
        buffer,
        area,
        snapshot.agent_view_label.as_deref(),
        waiting,
        layout.groups_shown,
        config,
        hits,
    ) {
        return;
    }

    // The marker gutter appears for every row as soon as any agent carries a mark.
    let gutter = agents
        .iter()
        .any(|agent| ring_groups::mark(&agent.tokens).is_some());
    let mut rows = Vec::with_capacity(agents.len() + layout.sections.len() * 2);
    for (index, section) in layout.sections.iter().enumerate() {
        if layout.show_headers {
            rows.push(AgentPanelRow::Header(index));
            if section.note.is_some() {
                rows.push(AgentPanelRow::Note(index));
            }
        }
        rows.extend(
            section
                .visible
                .iter()
                .filter_map(|member| agent_row(snapshot, &agents[*member].pane_id, config, None))
                .map(AgentPanelRow::Agent),
        );
    }
    render_agent_list(
        buffer,
        area,
        &rows,
        snapshot
            .agent_view_label
            .as_ref()
            .map(|_| " no matching agents"),
        config,
        agent_scroll,
        hits,
        |row| match row {
            AgentPanelRow::Header(_) | AgentPanelRow::Note(_) => 1,
            AgentPanelRow::Agent(row) => row.rows.len(),
        },
        |buffer, rect, row, hits| match row {
            AgentPanelRow::Header(section) => {
                let section = &layout.sections[*section];
                super::render::sidebar::render_ring_group_header(buffer, rect, section, config);
                hits.ring_headers.push(RingHeaderHit {
                    panel: ring_groups::Panel::Agents,
                    id: section.id.clone(),
                    label: section.label.clone(),
                    note: section.note.clone(),
                    area: rect,
                    collapsed: section.collapsed,
                });
            }
            AgentPanelRow::Note(section) => super::render::sidebar::render_ring_group_note(
                buffer,
                rect,
                &layout.sections[*section],
                &config.palette,
            ),
            AgentPanelRow::Agent(row) => {
                hits.agents.push((rect, row.pane_id.clone()));
                let content =
                    super::render::sidebar::ring_grouped_content(rect, layout.show_headers);
                if row.focused {
                    buffer.set_style(rect, Style::default().bg(config.palette.active_row_bg));
                }
                super::render::sidebar::render_ring_guide(buffer, rect, content, &config.palette);
                if content.x == rect.x {
                    render_ring_agent_row(buffer, content, row, gutter, config);
                } else {
                    // In a group the marker takes the guide line's place on the row's first
                    // line, so the row keeps the indent of the rows around it.
                    if let Some((symbol, style)) = ring_marker(row, &config.palette) {
                        put_text(buffer, rect.x.saturating_add(1), rect.y, 1, symbol, style);
                    }
                    render_agent_row(buffer, content, row, config);
                }
                if let Some(agent) = agents.iter().find(|agent| agent.pane_id == row.pane_id) {
                    super::ring_tags::draw(
                        buffer,
                        Rect::new(content.x, rect.y, content.width, 1),
                        &super::ring_tags::of(&agent.tokens),
                        &config.palette,
                    );
                }
            }
        },
    );
}

/// The marker for a row's place in the queue: current, next or the one before.
fn ring_marker(row: &AgentRow, palette: &Palette) -> Option<(&'static str, Style)> {
    match row.mark? {
        ring_groups::Mark::Current => Some(("▶", Style::default().fg(palette.accent))),
        ring_groups::Mark::Next => Some(("›", Style::default().fg(palette.yellow))),
        ring_groups::Mark::Previous => Some((
            "↩",
            Style::default()
                .fg(palette.overlay0)
                .add_modifier(Modifier::DIM),
        )),
    }
}

/// An agent row with Ring's two-cell marker gutter in front when `gutter` is on.
fn render_ring_agent_row(
    buffer: &mut Buffer,
    rect: Rect,
    row: &AgentRow,
    gutter: bool,
    config: &ClientShellConfig,
) {
    const GUTTER: u16 = 2;
    if !gutter || rect.width <= GUTTER {
        render_agent_row(buffer, rect, row, config);
        return;
    }
    let palette = &config.palette;
    if row.focused {
        buffer.set_style(
            Rect::new(rect.x, rect.y, GUTTER, rect.height),
            Style::default().bg(palette.active_row_bg),
        );
    }
    if let Some((symbol, style)) = ring_marker(row, palette) {
        put_text(buffer, rect.x, rect.y, 1, symbol, style);
    }
    render_agent_row(
        buffer,
        Rect::new(rect.x + GUTTER, rect.y, rect.width - GUTTER, rect.height),
        row,
        config,
    );
}

pub(super) fn render_agent_panel_header(
    buffer: &mut Buffer,
    area: Rect,
    agent_view_label: Option<&str>,
    ring_waiting: usize,
    groups_shown: Option<bool>,
    config: &ClientShellConfig,
    hits: &mut ShellHitMap,
) -> bool {
    if area.height == 0 {
        return false;
    }
    put_text(
        buffer,
        area.x,
        area.y,
        area.width,
        &"─".repeat(area.width as usize),
        Style::default().fg(config.palette.surface_dim),
    );
    if area.height < 2 {
        return false;
    }
    put_text(
        buffer,
        area.x,
        area.y + 1,
        area.width,
        " agents",
        Style::default()
            .fg(config.palette.overlay0)
            .add_modifier(Modifier::BOLD),
    );
    let sort_label = agent_view_label.unwrap_or(match config.agent_panel_sort {
        crate::config::AgentPanelSortConfig::Spaces => "grouped",
        crate::config::AgentPanelSortConfig::Priority => "priority",
    });
    let sort_width = display_width(sort_label).min(area.width as usize) as u16;
    let sort_rect = Rect::new(
        area.right().saturating_sub(sort_width),
        area.y + 1,
        sort_width,
        1,
    );
    hits.agent_sort_toggle = if config.mouse_capture && agent_view_label.is_none() {
        sort_rect
    } else {
        Rect::default()
    };
    // With Ring groups in the panel, a second label says whether they are shown. A click on it
    // swaps between the groups and one list of every agent.
    let mut labels_x = sort_rect.x;
    hits.agent_groups_toggle = Rect::default();
    if let Some(shown) = groups_shown {
        let label = if shown { "groups" } else { "flat" };
        let width = display_width(label) as u16;
        let x = sort_rect.x.saturating_sub(width + 1);
        if x > area.x + display_width(" agents") as u16 {
            put_text(
                buffer,
                x,
                sort_rect.y,
                width,
                label,
                Style::default().fg(config.palette.overlay0),
            );
            if config.mouse_capture {
                hits.agent_groups_toggle = Rect::new(x, sort_rect.y, width, 1);
            }
            labels_x = x;
        }
    }
    if ring_waiting > 0 {
        // Ring's waiting count sits to the left of the sort label and is not part of its click
        // area, so the label still says how the list is sorted or filtered. A narrow sidebar
        // gets the bare number.
        let title_end = area.x + display_width(" agents") as u16 + 1;
        for text in [format!("{ring_waiting} waiting"), ring_waiting.to_string()] {
            let width = display_width(&text) as u16;
            let x = labels_x.saturating_sub(width + 1);
            if x >= title_end {
                put_text(
                    buffer,
                    x,
                    sort_rect.y,
                    width,
                    &text,
                    Style::default()
                        .fg(config.palette.accent)
                        .add_modifier(Modifier::BOLD),
                );
                break;
            }
        }
    }
    put_text(
        buffer,
        sort_rect.x,
        sort_rect.y,
        sort_rect.width,
        sort_label,
        Style::default()
            .fg(if agent_view_label.is_some() {
                config.palette.accent
            } else {
                config.palette.overlay0
            })
            .add_modifier(Modifier::BOLD),
    );
    true
}

pub(super) fn render_agent_list<T>(
    buffer: &mut Buffer,
    area: Rect,
    rows: &[T],
    empty_message: Option<&str>,
    config: &ClientShellConfig,
    agent_scroll: &mut usize,
    hits: &mut ShellHitMap,
    row_lines: impl Fn(&T) -> usize,
    mut render_row: impl FnMut(&mut Buffer, Rect, &T, &mut ShellHitMap),
) {
    let body = Rect::new(
        area.x,
        area.y.saturating_add(3),
        area.width,
        area.height.saturating_sub(3),
    );
    hits.agent_body = body;
    if body.is_empty() || rows.is_empty() {
        *agent_scroll = 0;
        if let Some(message) = empty_message.filter(|_| !body.is_empty()) {
            put_text(
                buffer,
                body.x,
                body.y,
                body.width,
                message,
                Style::default()
                    .fg(config.palette.overlay0)
                    .add_modifier(Modifier::DIM),
            );
        }
        return;
    }

    let row_heights = rows
        .iter()
        .map(|row| row_lines(row).max(1).min(u16::MAX as usize) as u16)
        .collect::<Vec<_>>();
    let gaps = rows
        .iter()
        .enumerate()
        .map(|(index, _)| {
            if index + 1 < rows.len() {
                config.agents.row_gap
            } else {
                0
            }
        })
        .collect::<Vec<_>>();
    let metrics =
        super::scroll::list_scroll_metrics(&row_heights, &gaps, body.height, *agent_scroll);
    hits.agent_max_scroll = metrics.max_offset_from_bottom;
    hits.agent_scroll_metrics = Some(metrics);
    *agent_scroll = metrics
        .max_offset_from_bottom
        .saturating_sub(metrics.offset_from_bottom);
    let show_scrollbar = metrics.max_offset_from_bottom > 0 && body.width > 1;
    let content_width = body.width.saturating_sub(u16::from(show_scrollbar));
    let mut y = body.y;
    for (index, row) in rows.iter().enumerate().skip(*agent_scroll) {
        let height = row_heights[index].min(body.height);
        if y.saturating_add(height) > body.bottom() {
            break;
        }
        let rect = Rect::new(body.x, y, content_width, height);
        render_row(buffer, rect, row, hits);
        y = y
            .saturating_add(height)
            .saturating_add(if index + 1 < rows.len() {
                config.agents.row_gap
            } else {
                0
            });
    }

    if show_scrollbar {
        let track = Rect::new(body.right().saturating_sub(1), body.y, 1, body.height);
        hits.agent_scrollbar = track;
        super::scroll::render_list_scrollbar(buffer, track, metrics, &config.palette);
    }
}

pub(super) fn agent_row(
    snapshot: &ClientShellSnapshot,
    pane_id: &str,
    config: &ClientShellConfig,
    machine: Option<&str>,
) -> Option<AgentRow> {
    let agent = snapshot
        .agents
        .iter()
        .find(|agent| agent.pane_id == pane_id)?;
    let workspace = snapshot
        .workspaces
        .iter()
        .find(|workspace| workspace.workspace_id == agent.workspace_id)?;
    let tab = snapshot.tabs.iter().find(|tab| tab.tab_id == agent.tab_id);
    let pane = snapshot
        .panes
        .iter()
        .find(|pane| pane.pane_id == agent.pane_id);
    let tab_count = snapshot
        .tabs
        .iter()
        .filter(|candidate| candidate.workspace_id == agent.workspace_id)
        .count();
    let tab_label = tab
        .filter(|tab| tab_count > 1 || tab.custom_label)
        .map(|tab| tab.label.as_str());
    let agent_label = agent
        .display_agent
        .as_deref()
        .or(agent.name.as_deref())
        .or(agent.agent.as_deref())
        .or(agent.title.as_deref());
    let labels = agent
        .state_labels
        .iter()
        .cloned()
        .collect::<HashMap<_, _>>();
    let tokens = agent.tokens.iter().cloned().collect::<HashMap<_, _>>();
    let state_text = labels
        .get(status_text(agent.agent_status))
        .map(String::as_str)
        .unwrap_or_else(|| sidebar_status_text(agent.agent_status));
    let canonical_agent = agent
        .agent
        .as_deref()
        .and_then(crate::detect::parse_agent_label);
    let rows = crate::ui::sidebar_agent_rows(
        &config.agents,
        crate::ui::AgentTokenContext {
            machine,
            workspace: &workspace.label,
            tab: tab_label,
            pane: agent
                .title
                .as_deref()
                .or_else(|| pane.and_then(|pane| pane.label.as_deref())),
            agent_label,
            terminal_title: agent.terminal_title.as_deref(),
            terminal_title_stripped: agent.terminal_title_stripped.as_deref(),
            canonical_agent,
            tokens: &tokens,
        },
        state_text,
    );
    Some(AgentRow {
        pane_id: agent.pane_id.clone(),
        status: agent.agent_status,
        focused: agent.focused,
        rows,
        mark: ring_groups::mark(&agent.tokens),
    })
}

pub(super) fn render_agent_row(
    buffer: &mut Buffer,
    rect: Rect,
    row: &AgentRow,
    config: &ClientShellConfig,
) {
    let palette = &config.palette;
    let row_style = if row.focused {
        Style::default().bg(palette.active_row_bg)
    } else {
        Style::default()
    };
    let name_style = if row.focused {
        Style::default()
            .fg(palette.text)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
            .fg(palette.subtext0)
            .add_modifier(Modifier::BOLD)
    };
    let status_style = Style::default().fg(status_color(row.status, palette));
    let secondary = Style::default().fg(palette.overlay0);
    let icon = (
        status_icon(row.status, config.status_indicators),
        Style::default().fg(status_color(row.status, palette)),
    );
    let rows = if row.rows.is_empty() {
        vec![vec![crate::ui::ResolvedToken {
            kind: crate::ui::ResolvedTokenKind::StateIcon,
            style: Default::default(),
        }]]
    } else {
        row.rows.clone()
    };
    for (index, tokens) in rows.iter().take(rect.height as usize).enumerate() {
        let indent = if index == 0 { 1 } else { 3 };
        let mut spans = vec![ratatui::text::Span::raw(" ".repeat(indent))];
        spans.extend(crate::ui::resolved_token_spans(
            tokens,
            icon,
            status_style,
            name_style,
            secondary,
            secondary,
            palette,
            rect.width.saturating_sub(indent as u16) as usize,
        ));
        Paragraph::new(Line::from(spans)).style(row_style).render(
            Rect::new(rect.x, rect.y + index as u16, rect.width, 1),
            buffer,
        );
    }
}

fn put_text(buffer: &mut Buffer, x: u16, y: u16, width: u16, text: &str, style: Style) {
    for (offset, character) in text.chars().take(width as usize).enumerate() {
        if let Some(cell) = buffer.cell_mut((x + offset as u16, y)) {
            cell.set_char(character).set_style(style);
        }
    }
}

fn display_width(text: &str) -> usize {
    unicode_width::UnicodeWidthStr::width(text)
}

fn sidebar_status_text(status: crate::api::schema::AgentStatus) -> &'static str {
    use crate::api::schema::AgentStatus;
    match status {
        AgentStatus::Blocked => "blocked",
        AgentStatus::Done => "done",
        AgentStatus::Working => "working",
        AgentStatus::Idle | AgentStatus::Unknown => "idle",
    }
}
