//! `ring stats`: the numbers the baseline measured, from Ring's own event log, so the two can
//! be compared. Pure: the command supplies the log's text, the time and the local offset.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

/// One usable line of the event log.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct LoggedEvent {
    pub at: u64,
    pub kind: String,
    pub conversation: String,
}

/// The usable lines of an event log; anything else is skipped.
pub fn parse(log: &str) -> Vec<LoggedEvent> {
    log.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stats {
    /// Days from the first event to now, at least 1.
    pub days: u64,
    /// Distinct conversations answered, per day that had any answer.
    pub moved_per_day_mean: f64,
    pub moved_per_day_median: f64,
    /// Completed waits: a `waiting` and the next `answered`.
    pub waits: usize,
    pub median_wait_secs: u64,
    pub within_5_min: usize,
    pub within_1_hour: usize,
    pub over_8_hours: usize,
    pub wait_minutes_over_8_hours_pct: f64,
    /// Waiting now: never answered, never closed.
    pub still_waiting: usize,
    /// Conversations not closed that have had no message for over 3 days.
    pub untouched_over_3_days: usize,
    pub conversations: usize,
}

const DAY: u64 = 86_400;
const EIGHT_HOURS: u64 = 8 * 3_600;

/// The middle value, or the mean of the middle two. 0 for nothing.
fn median(sorted: &[f64]) -> f64 {
    let half = sorted.len() / 2;
    match sorted.len() {
        0 => 0.0,
        count if count % 2 == 1 => sorted[half],
        _ => (sorted[half - 1] + sorted[half]) / 2.0,
    }
}

/// What the log says about one conversation.
#[derive(Default)]
struct Thread {
    waiting_since: Option<u64>,
    /// When Ring first logged it.
    first_event: Option<u64>,
    /// The user's last message to it.
    answered: Option<u64>,
    closed: bool,
}

impl Thread {
    /// When it was last touched: the last message, or failing that when Ring first saw it.
    /// Looking at it, skipping it or keeping it in the sweep is not a touch.
    fn touched(&self) -> u64 {
        self.answered.or(self.first_event).unwrap_or(0)
    }
}

pub fn compute(events: &[LoggedEvent], now: u64, utc_offset_secs: i64) -> Stats {
    // A tab is logged as `pane:<id>` until its conversation is known: not a conversation.
    let mut events: Vec<&LoggedEvent> = events
        .iter()
        .filter(|event| !event.conversation.starts_with("pane:"))
        .collect();
    events.sort_by_key(|event| event.at);
    let mut threads: BTreeMap<&str, Thread> = BTreeMap::new();
    let mut waits: Vec<u64> = Vec::new();
    let mut moved: BTreeMap<i64, BTreeSet<&str>> = BTreeMap::new();
    for event in &events {
        let thread = threads.entry(&event.conversation).or_default();
        thread.first_event.get_or_insert(event.at);
        thread.closed = event.kind == "closed";
        match event.kind.as_str() {
            // A second `waiting` before an answer is the same wait.
            "waiting" => {
                thread.waiting_since.get_or_insert(event.at);
            }
            "answered" => {
                if let Some(since) = thread.waiting_since.take() {
                    waits.push(event.at.saturating_sub(since));
                }
                thread.answered = Some(event.at);
                let day = (event.at as i64 + utc_offset_secs).div_euclid(DAY as i64);
                moved.entry(day).or_default().insert(&event.conversation);
            }
            // A closed tab ends its wait without an answer.
            "closed" => thread.waiting_since = None,
            _ => {}
        }
    }
    waits.sort_unstable();
    let per_day: Vec<f64> = {
        let mut counts: Vec<f64> = moved.values().map(|set| set.len() as f64).collect();
        counts.sort_by(f64::total_cmp);
        counts
    };
    let total: u64 = waits.iter().sum();
    let long: u64 = waits.iter().filter(|wait| **wait > EIGHT_HOURS).sum();
    let count = |within: &dyn Fn(u64) -> bool| waits.iter().filter(|wait| within(**wait)).count();
    let first = events.first().map_or(now, |event| event.at);
    Stats {
        days: now.saturating_sub(first).div_ceil(DAY).max(1),
        moved_per_day_mean: match per_day.len() {
            0 => 0.0,
            days => per_day.iter().sum::<f64>() / days as f64,
        },
        moved_per_day_median: median(&per_day),
        waits: waits.len(),
        median_wait_secs: median(&waits.iter().map(|wait| *wait as f64).collect::<Vec<_>>()) as u64,
        within_5_min: count(&|wait| wait <= 300),
        within_1_hour: count(&|wait| wait <= 3_600),
        over_8_hours: count(&|wait| wait > EIGHT_HOURS),
        wait_minutes_over_8_hours_pct: match total {
            0 => 0.0,
            total => long as f64 * 100.0 / total as f64,
        },
        still_waiting: threads
            .values()
            .filter(|thread| thread.waiting_since.is_some())
            .count(),
        untouched_over_3_days: threads
            .values()
            .filter(|thread| !thread.closed && now.saturating_sub(thread.touched()) > 3 * DAY)
            .count(),
        conversations: threads.len(),
    }
}

/// One line of the report: what, Ring's number, the baseline's.
fn row(what: &str, ring: &str, baseline: &str) -> String {
    format!("{what:<34}{ring:<14}{baseline}\n")
}

/// The report, with the baseline's number (2026-10-28 to 2026-11-24) beside each line.
pub fn render(stats: &Stats) -> String {
    let mut text = format!(
        "Ring stats: {} days, {} conversations, {} waits\n\n",
        stats.days, stats.conversations, stats.waits
    );
    text.push_str(&row("", "Ring", "baseline"));
    let moved = |value: f64| format!("{value:.1}");
    text.push_str(&row(
        "Sessions moved a day (mean)",
        &moved(stats.moved_per_day_mean),
        "7.1",
    ));
    text.push_str(&row(
        "Sessions moved a day (median)",
        &moved(stats.moved_per_day_median),
        "6",
    ));
    if stats.waits == 0 {
        text.push_str("Waits: no waits logged yet\n");
    } else {
        let share = |count: usize| format!("{:.0}%", count as f64 * 100.0 / stats.waits as f64);
        let minutes = format!("{:.1} min", stats.median_wait_secs as f64 / 60.0);
        text.push_str(&row("Median wait", &minutes, "2.4 min"));
        text.push_str(&row(
            "Answered within 5 min",
            &share(stats.within_5_min),
            "64%",
        ));
        text.push_str(&row(
            "Answered within 1 h",
            &share(stats.within_1_hour),
            "90%",
        ));
        text.push_str(&row("Answered after 8 h", &share(stats.over_8_hours), "4%"));
        text.push_str(&row(
            "Wait minutes from waits over 8 h",
            &format!("{:.1}%", stats.wait_minutes_over_8_hours_pct),
            "90.8%",
        ));
    }
    text.push_str(&row(
        "Untouched over 3 days",
        &format!("{} of {}", stats.untouched_over_3_days, stats.conversations),
        "60 of 113",
    ));
    text.push_str(&row("Waiting now", &stats.still_waiting.to_string(), ""));
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 86_400;
    const HOUR: u64 = 3_600;

    fn event(at: u64, kind: &str, conversation: &str) -> LoggedEvent {
        LoggedEvent {
            at,
            kind: kind.into(),
            conversation: conversation.into(),
        }
    }

    fn stats(events: &[LoggedEvent], now: u64) -> Stats {
        compute(events, now, 0)
    }

    #[test]
    fn a_wait_is_waiting_then_answered() {
        let got = stats(
            &[event(0, "waiting", "a"), event(120, "answered", "a")],
            200,
        );
        assert_eq!((got.waits, got.median_wait_secs), (1, 120));
        assert_eq!(
            (got.within_5_min, got.within_1_hour, got.over_8_hours),
            (1, 1, 0)
        );
        assert_eq!((got.still_waiting, got.conversations), (0, 1));
    }

    #[test]
    fn unpaired_and_repeated_events_do_not_count_twice() {
        let log = [
            event(10, "waiting", "a"),
            event(50, "waiting", "a"),
            event(110, "answered", "a"),
            event(120, "answered", "a"),
            event(130, "answered", "a"),
        ];
        let got = stats(&log, 200);
        assert_eq!((got.waits, got.median_wait_secs), (1, 100));
    }

    #[test]
    fn a_closed_tab_ends_a_wait_without_an_answer() {
        let got = stats(&[event(0, "waiting", "a"), event(50, "closed", "a")], 200);
        assert_eq!((got.waits, got.still_waiting), (0, 0));
    }

    #[test]
    fn an_open_wait_is_still_waiting() {
        let got = stats(&[event(0, "waiting", "a")], 200);
        assert_eq!((got.waits, got.still_waiting), (0, 1));
    }

    #[test]
    fn damaged_lines_are_skipped() {
        let log = "not json\n{\"at\":1}\n{\"at\":\"x\",\"kind\":\"waiting\",\"conversation\":\"a\"}\n\n\
                   {\"at\":5,\"kind\":\"waiting\",\"conversation\":\"a\",\"extra\":true}\n\
                   {\"at\":6,\"kind\":\"from-the-future\",\"conversation\":\"a\"}\n{\"at\":7,\"kind\":\"wai";
        let events = parse(log);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0], event(5, "waiting", "a"));
        // The unknown kind changes no number.
        let got = stats(&events, 100);
        assert_eq!((got.waits, got.still_waiting, got.conversations), (0, 1, 1));
    }

    #[test]
    fn tabs_with_no_conversation_id_are_not_conversations() {
        // The daemon logs a tab under `pane:<id>` until it learns the conversation.
        let log = [event(0, "visited", "pane:w1:p1"), event(5, "waiting", "a")];
        let got = stats(&log, 100);
        assert_eq!((got.conversations, got.still_waiting), (1, 1));
    }

    #[test]
    fn events_out_of_order_are_sorted_by_time() {
        let got = stats(
            &[event(120, "answered", "a"), event(0, "waiting", "a")],
            200,
        );
        assert_eq!(got.waits, 1);
    }

    #[test]
    fn moved_per_day_counts_distinct_conversations() {
        let log = [
            event(10, "answered", "a"),
            event(20, "answered", "a"),
            event(30, "answered", "b"),
            event(DAY + 10, "answered", "a"),
            event(DAY + 20, "visited", "c"),
        ];
        let got = stats(&log, 2 * DAY);
        assert_eq!(
            (got.moved_per_day_mean, got.moved_per_day_median),
            (1.5, 1.5)
        );
        assert_eq!(got.days, 2);
    }

    #[test]
    fn days_follow_the_local_offset() {
        // 23:00 and 01:00 UTC: one local day at UTC-8, two days at UTC.
        let log = [
            event(DAY - HOUR, "answered", "a"),
            event(DAY + HOUR, "answered", "b"),
        ];
        assert_eq!(
            compute(&log, 2 * DAY, -8 * HOUR as i64).moved_per_day_mean,
            2.0
        );
        assert_eq!(compute(&log, 2 * DAY, 0).moved_per_day_mean, 1.0);
    }

    #[test]
    fn long_waits_carry_the_minutes() {
        let log = [
            event(0, "waiting", "a"),
            event(60, "answered", "a"),
            event(100, "waiting", "b"),
            event(100 + 10 * HOUR, "answered", "b"),
        ];
        let got = stats(&log, DAY);
        assert_eq!(
            (
                got.waits,
                got.over_8_hours,
                got.within_5_min,
                got.within_1_hour
            ),
            (2, 1, 1, 1)
        );
        assert!(got.wait_minutes_over_8_hours_pct > 99.0);
        // An even count: the median is the mean of the middle two.
        assert_eq!(got.median_wait_secs, (60 + 10 * HOUR) / 2);
    }

    #[test]
    fn untouched_counts_open_conversations_only() {
        let now = 10 * DAY;
        let log = [
            event(now - 4 * DAY, "answered", "a"),
            event(now - 4 * DAY - 10, "answered", "b"),
            event(now - 4 * DAY, "closed", "b"),
            event(now - DAY, "answered", "c"),
        ];
        let got = stats(&log, now);
        assert_eq!((got.untouched_over_3_days, got.conversations), (1, 3));
    }

    #[test]
    fn only_input_counts_as_a_touch() {
        let now = 10 * DAY;
        let log = [
            // Seen by Ring 5 days ago and never answered: untouched, though visited yesterday.
            event(now - 5 * DAY, "opened", "a"),
            event(now - DAY, "visited", "a"),
            event(now - DAY, "swept", "a"),
            // Answered 4 days ago, waiting since: untouched.
            event(now - 4 * DAY, "answered", "b"),
            event(now - 4 * DAY + 60, "waiting", "b"),
            // Opened long ago, answered yesterday: touched.
            event(now - 9 * DAY, "opened", "c"),
            event(now - DAY, "answered", "c"),
            // Opened two days ago: not yet 3 days.
            event(now - 2 * DAY, "opened", "d"),
        ];
        let got = stats(&log, now);
        assert_eq!((got.untouched_over_3_days, got.conversations), (2, 4));
    }

    #[test]
    fn an_empty_log_is_all_zero() {
        let got = stats(&[], 1_000);
        assert_eq!(got.days, 1);
        assert_eq!((got.waits, got.conversations, got.still_waiting), (0, 0, 0));
        assert_eq!(
            (got.moved_per_day_mean, got.wait_minutes_over_8_hours_pct),
            (0.0, 0.0)
        );
        assert!(render(&got).contains("no waits logged yet"));
    }

    #[test]
    fn render_shows_the_baseline_beside_each_number() {
        let log = [
            event(0, "waiting", "a"),
            event(150, "answered", "a"),
            event(200, "waiting", "b"),
        ];
        let text = render(&stats(&log, DAY));
        assert!(
            text.starts_with("Ring stats: 1 days, 2 conversations, 1 waits\n"),
            "{text}"
        );
        for wanted in [
            "7.1",
            "2.4 min",
            "90.8%",
            "60 of 113",
            "2.5 min",
            "0 of 2",
            "100%",
        ] {
            assert!(text.contains(wanted), "{wanted}: {text}");
        }
        for line in text.lines() {
            assert!(line.chars().count() <= 70, "{line}");
        }
    }
}
