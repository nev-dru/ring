use std::collections::HashSet;

use super::super::ring_groups::*;
use crate::api::schema::AgentStatus;

fn toks(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn member(
    tokens: &[(String, String)],
    status: AgentStatus,
    focused: bool,
    follows: Option<usize>,
) -> Member<'_> {
    Member {
        tokens,
        status,
        focused,
        follows,
    }
}

#[test]
fn token_ignores_empty_values_and_a_leading_dollar() {
    let t = toks(&[("ring_group", "billing"), ("ring_wait", "")]);
    assert_eq!(token(&t, "ring_group"), Some("billing"));
    assert_eq!(token(&t, "$ring_group"), Some("billing"));
    assert_eq!(token(&t, "ring_wait"), None);
    assert_eq!(token(&t, "missing"), None);
}

#[test]
fn names_are_trimmed_squeezed_capped_and_ungrouped_is_reserved() {
    assert_eq!(normalize_name("  Q4   launch "), Some("Q4 launch".into()));
    assert_eq!(normalize_name(""), None);
    assert_eq!(normalize_name("   "), None);
    assert_eq!(normalize_name("Ungrouped"), None);
    assert_eq!(normalize_name(&"x".repeat(60)).unwrap().chars().count(), 40);
}

#[test]
fn notes_are_one_line_and_capped() {
    assert_eq!(normalize_note(" due\nFriday "), Some("due Friday".into()));
    assert_eq!(normalize_note(""), None);
    assert_eq!(
        normalize_note(&"y".repeat(200)).unwrap().chars().count(),
        80
    );
}

#[test]
fn identity_ignores_case_and_treats_ungrouped_as_none() {
    assert_eq!(group_id(Some("Tooling")), group_id(Some("tooling")));
    assert_eq!(group_id(Some("UNGROUPED")), GroupId::Ungrouped);
    assert_eq!(group_id(None), GroupId::Ungrouped);
    assert!(group_id(Some("zebra")) < GroupId::Ungrouped);
}

#[test]
fn marks_parse_only_the_three_known_values() {
    assert_eq!(mark(&toks(&[("ring_mark", "cur")])), Some(Mark::Current));
    assert_eq!(mark(&toks(&[("ring_mark", "next")])), Some(Mark::Next));
    assert_eq!(mark(&toks(&[("ring_mark", "prev")])), Some(Mark::Previous));
    assert_eq!(mark(&toks(&[("ring_mark", "other")])), None);
}

#[test]
fn collapse_keys_differ_by_panel_and_ignore_case() {
    assert_eq!(
        collapse_key(Panel::Spaces, &group_id(Some("Tooling"))),
        "ring:tooling"
    );
    assert_eq!(
        collapse_key(Panel::Agents, &group_id(Some("Tooling"))),
        "ring-agents:tooling"
    );
    assert_eq!(
        collapse_key(Panel::Spaces, &GroupId::Ungrouped),
        "ring:ungrouped"
    );
}

#[test]
fn no_groups_means_no_headers_and_one_section_in_input_order() {
    let a = toks(&[]);
    let b = toks(&[]);
    let m = [
        member(&a, AgentStatus::Idle, false, None),
        member(&b, AgentStatus::Blocked, true, None),
    ];
    let l = layout(Panel::Spaces, &m, &HashSet::new());
    assert!(!l.show_headers);
    assert_eq!(l.sections.len(), 1);
    assert_eq!(l.sections[0].visible, vec![0, 1]);
}

#[test]
fn groups_sort_by_name_ungrouped_last_and_merge_case_variants() {
    let z = toks(&[("ring_group", "zeta")]);
    let n = toks(&[]);
    let a1 = toks(&[("ring_group", "Alpha"), ("ring_group_note", "first note")]);
    let a2 = toks(&[("ring_group", "alpha")]);
    let m = [
        member(&z, AgentStatus::Idle, false, None),
        member(&n, AgentStatus::Idle, false, None),
        member(&a1, AgentStatus::Idle, false, None),
        member(&a2, AgentStatus::Blocked, false, None),
    ];
    let l = layout(Panel::Agents, &m, &HashSet::new());
    assert!(l.show_headers);
    let labels: Vec<_> = l.sections.iter().map(|s| s.label.as_str()).collect();
    // Rows in no group sit under a plain dash header, not a word that looks like a group name.
    assert_eq!(labels, ["Alpha", "zeta", "---"]);
    assert_eq!(l.sections[0].members, vec![2, 3]);
    assert_eq!(l.sections[0].note.as_deref(), Some("first note"));
    assert_eq!(l.sections[0].urgent, AgentStatus::Blocked);
}

#[test]
fn a_collapsed_group_keeps_only_the_focused_member_visible() {
    let a = toks(&[("ring_group", "alpha")]);
    let m = [
        member(&a, AgentStatus::Idle, false, None),
        member(&a, AgentStatus::Idle, true, None),
        member(&a, AgentStatus::Idle, false, None),
    ];
    let collapsed: HashSet<String> = ["ring:alpha".to_string()].into();
    let l = layout(Panel::Spaces, &m, &collapsed);
    assert!(l.sections[0].collapsed);
    assert_eq!(l.sections[0].members, vec![0, 1, 2]);
    assert_eq!(l.sections[0].visible, vec![1]);
}

#[test]
fn a_follower_takes_its_leaders_group_and_ignores_its_own_token() {
    let parent = toks(&[("ring_group", "alpha")]);
    let child = toks(&[("ring_group", "beta")]);
    let m = [
        member(&parent, AgentStatus::Idle, false, None),
        member(&child, AgentStatus::Blocked, false, Some(0)),
    ];
    let l = layout(Panel::Spaces, &m, &HashSet::new());
    assert_eq!(l.sections.len(), 1);
    assert_eq!(l.sections[0].members, vec![0, 1]);
    assert_eq!(l.sections[0].urgent, AgentStatus::Blocked);
}

#[test]
fn collapsed_state_is_ignored_when_there_are_no_headers() {
    let n = toks(&[]);
    let m = [
        member(&n, AgentStatus::Idle, false, None),
        member(&n, AgentStatus::Idle, false, None),
    ];
    let collapsed: HashSet<String> = ["ring:ungrouped".to_string()].into();
    let l = layout(Panel::Spaces, &m, &collapsed);
    assert_eq!(l.sections[0].visible, vec![0, 1]);
}
