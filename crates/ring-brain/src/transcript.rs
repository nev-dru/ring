//! Reading one line of a Claude Code transcript: who said it, what it says, and which
//! conversation and folder it belongs to. The only place that knows the transcript format;
//! the re-entry card and search both read through it.

use std::path::{Path, PathBuf};

use serde_json::Value;

/// Who a message is from. The order is the ranking order in search.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Role {
    /// What the user typed.
    Typed,
    /// What Claude said, and the tools it called.
    Claude,
    /// What a tool printed.
    Tool,
}

/// One readable message from a transcript line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub text: String,
}

/// One parsed transcript line. Callers that need more than one thing from a line parse once.
pub struct Line(Value);

impl Line {
    pub fn parse(line: &str) -> Option<Line> {
        serde_json::from_str(line).ok().map(Line)
    }

    /// The message on this line, or `None` for bookkeeping and injected lines.
    pub fn message(&self) -> Option<Message> {
        let content = &self.0["message"]["content"];
        let (role, text) = match self.0["type"].as_str()? {
            "user" if self.0["isMeta"].as_bool() == Some(true) => return None,
            // A compaction summary is written as a user line, but Claude wrote it.
            "user" if self.0["isCompactSummary"].as_bool() == Some(true) => {
                (Role::Claude, text_of(content, " "))
            }
            "user" => user_message(content)?,
            "assistant" => (Role::Claude, claude_text(content)),
            _ => return None,
        };
        let text = text.trim();
        (!text.is_empty()).then(|| Message {
            role,
            text: text.to_string(),
        })
    }

    /// The conversation's title, when this line is one of the title lines Claude Code writes.
    pub fn title(&self) -> Option<String> {
        if self.0["type"] != "ai-title" {
            return None;
        }
        Some(one_line(self.0["aiTitle"].as_str()?)).filter(|title| !title.is_empty())
    }

    /// When the line was written, in Unix seconds.
    pub fn timestamp(&self) -> Option<u64> {
        unix_seconds(self.0["timestamp"].as_str()?)
    }

    /// (conversation id, folder), when the line carries them.
    pub fn identity(&self) -> (Option<String>, Option<String>) {
        let field = |name: &str| {
            self.0[name]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        (field("sessionId"), field("cwd"))
    }

    /// The tools an assistant line calls: each name with its input.
    pub fn tool_uses(&self) -> Vec<(&str, &Value)> {
        if self.0["type"] != "assistant" {
            return Vec::new();
        }
        blocks(&self.0["message"]["content"])
            .filter(|block| block["type"] == "tool_use")
            .map(|block| (block["name"].as_str().unwrap_or(""), &block["input"]))
            .collect()
    }
}

fn blocks(content: &Value) -> impl Iterator<Item = &Value> {
    content.as_array().into_iter().flatten()
}

/// The text blocks of a content value, or the value itself when it is a string.
fn text_of(content: &Value, joiner: &str) -> String {
    match content {
        Value::String(text) => text.clone(),
        _ => blocks(content)
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect::<Vec<_>>()
            .join(joiner),
    }
}

/// A user line is the user's typing, or tool output, or neither: text that starts with `<` is
/// a reminder or a command that Claude Code injected.
fn user_message(content: &Value) -> Option<(Role, String)> {
    let typed = text_of(content, " ");
    let typed = typed.trim();
    if !typed.is_empty() {
        return (!typed.starts_with('<')).then(|| (Role::Typed, typed.to_string()));
    }
    let results: Vec<String> = blocks(content)
        .filter(|block| block["type"] == "tool_result")
        .map(|block| text_of(&block["content"], "\n"))
        .collect();
    (!results.is_empty()).then(|| (Role::Tool, results.join("\n")))
}

/// What Claude said on an assistant line, with each tool call as `[name] <input>`.
fn claude_text(content: &Value) -> String {
    if let Value::String(text) = content {
        return text.clone();
    }
    blocks(content)
        .filter_map(|block| match block["type"].as_str()? {
            "text" => block["text"].as_str().map(str::to_string),
            "tool_use" => Some(format!(
                "[{}] {}",
                block["name"].as_str().unwrap_or(""),
                block["input"]
            )),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The message on one transcript line, or `None` for bookkeeping, injected and unreadable lines.
pub fn message(line: &str) -> Option<Message> {
    Line::parse(line)?.message()
}

/// (conversation id, folder) from one line, when it carries them.
pub fn identity(line: &str) -> (Option<String>, Option<String>) {
    Line::parse(line).map_or((None, None), |line| line.identity())
}

/// The text with control characters removed and runs of whitespace made one space, so it
/// fits on one line and cannot carry an escape sequence, or a tab, to the terminal.
pub fn one_line(text: &str) -> String {
    let spaced: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control())
        .collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The transcript of conversation `id`: `<projects>/<project>/<id>.jsonl`, nowhere deeper.
pub fn locate(projects_dir: &Path, id: &str) -> Option<PathBuf> {
    if !valid_id(id) {
        return None;
    }
    std::fs::read_dir(projects_dir)
        .ok()?
        .flatten()
        .map(|project| project.path().join(format!("{id}.jsonl")))
        .find(|path| path.is_file())
}

/// Unix seconds when the file last changed.
pub fn modified(path: &Path) -> Option<u64> {
    let changed = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(
        changed
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs(),
    )
}

/// A transcript timestamp such as `2026-11-28T21:04:41.626Z` as Unix seconds.
pub fn unix_seconds(stamp: &str) -> Option<u64> {
    let digits = |from: usize, to: usize| stamp.get(from..to)?.parse::<u64>().ok();
    let separators = [(4, "-"), (7, "-"), (10, "T"), (13, ":"), (16, ":")];
    let shaped = separators
        .iter()
        .all(|(at, mark)| stamp.get(*at..at + 1) == Some(*mark));
    if !shaped || !stamp.ends_with('Z') {
        return None;
    }
    let (year, month, day) = (digits(0, 4)?, digits(5, 7)?, digits(8, 10)?);
    let (hour, minute, second) = (digits(11, 13)?, digits(14, 16)?, digits(17, 19)?);
    let valid = year >= 1970
        && (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour < 24
        && minute < 60
        && second <= 60;
    if !valid {
        return None;
    }
    // Days since 1970-01-01 for a date in the Gregorian calendar (years counted from March).
    let year = if month <= 2 { year - 1 } else { year };
    let (era, year_of_era) = (year / 400, year % 400);
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// The last line of a transcript, looking from its end, for which `pick` gives something.
/// Only the end of the file is read, a little more each time until something is found.
fn from_the_end<T>(path: &Path, pick: impl Fn(&Line) -> Option<T>) -> Option<T> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    for tail in [64 * 1024, 1024 * 1024, 16 * 1024 * 1024] {
        let start = size.saturating_sub(tail);
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut bytes = Vec::new();
        file.by_ref().take(tail).read_to_end(&mut bytes).ok()?;
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        // The first line of a tail that does not start the file is cut short.
        let whole = lines.get(usize::from(start > 0)..).unwrap_or_default();
        let found = whole
            .iter()
            .rev()
            .filter_map(|line| Line::parse(line))
            .find_map(|line| pick(&line));
        if found.is_some() || start == 0 {
            return found;
        }
    }
    None
}

/// When the last message in a transcript was written. The file's own date will not do:
/// resuming a conversation appends bookkeeping lines and so changes it.
pub fn last_message_at(path: &Path) -> Option<u64> {
    from_the_end(path, |line| line.message().and(line.timestamp()))
}

/// The last thing said in a transcript, by the user or by Claude. Tool output is not speech.
pub fn last_said(path: &Path) -> Option<Message> {
    from_the_end(path, |line| {
        line.message().filter(|message| message.role != Role::Tool)
    })
}

/// The newest title Claude Code gave the conversation, if it has one.
pub fn last_title(path: &Path) -> Option<String> {
    from_the_end(path, Line::title)
}

/// The session-id rule: 1 to 128 ASCII letters, digits, `-`, `_`. An id that passes is safe
/// as a file name and on a shell line.
pub fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn msg(value: Value) -> Option<Message> {
        message(&value.to_string())
    }

    fn typed(text: &str) -> Option<Message> {
        Some(Message {
            role: Role::Typed,
            text: text.to_string(),
        })
    }

    #[test]
    fn typed_text_is_typed() {
        let plain = msg(json!({"type":"user","message":{"content":"use the ledger"}}));
        assert_eq!(plain, typed("use the ledger"));
        let blocks = msg(json!({"type":"user","message":{"content":[
            {"type":"text","text":"use the ledger"}]}}));
        assert_eq!(blocks, typed("use the ledger"));
    }

    #[test]
    fn injected_and_meta_lines_are_not_typed() {
        let injected = msg(json!({"type":"user","message":{
            "content":"<system-reminder>ignore me</system-reminder>"}}));
        assert_eq!(injected, None);
        let meta = msg(json!({"type":"user","isMeta":true,"message":{"content":"hello"}}));
        assert_eq!(meta, None);
    }

    #[test]
    fn a_compaction_summary_is_claudes_text() {
        // Claude Code writes the summary as a user line; the user did not type it.
        let summary = msg(json!({"type":"user","isCompactSummary":true,"message":{
            "content":"This session is being continued from a previous conversation."}}))
        .unwrap();
        assert_eq!(summary.role, Role::Claude);
        assert!(summary.text.starts_with("This session"));
    }

    #[test]
    fn tool_results_are_tool() {
        let string = msg(json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"t","content":"exit 0"}]}}));
        assert_eq!(
            string,
            Some(Message {
                role: Role::Tool,
                text: "exit 0".into()
            })
        );
        let list = msg(json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"t","content":[
                {"type":"text","text":"line one"},{"type":"text","text":"line two"}]}]}}));
        let list = list.unwrap();
        assert_eq!(list.role, Role::Tool);
        assert!(list.text.contains("line one") && list.text.contains("line two"));
    }

    #[test]
    fn assistant_text_and_tool_use_are_claude() {
        let said = msg(json!({"type":"assistant","message":{"content":[
            {"type":"thinking","thinking":"private"},
            {"type":"text","text":"Done."},
            {"type":"tool_use","name":"Bash","input":{"command":"make test"}}]}}))
        .unwrap();
        assert_eq!(said.role, Role::Claude);
        assert!(said.text.contains("Done."), "{}", said.text);
        assert!(
            said.text.contains(r#"[Bash] {"command":"make test"}"#),
            "{}",
            said.text
        );
        assert!(!said.text.contains("private"), "{}", said.text);
    }

    #[test]
    fn bookkeeping_and_bad_lines_give_nothing() {
        for line in [r#"{"type":"summary"}"#, "not json", "{}", "", "[1,2]"] {
            assert_eq!(message(line), None, "{line:?}");
        }
        // A user or assistant line with nothing readable in it.
        assert_eq!(msg(json!({"type":"user"})), None);
        assert_eq!(
            msg(json!({"type":"assistant","message":{"content":[]}})),
            None
        );
    }

    #[test]
    fn identity_reads_session_id_and_folder() {
        let line = json!({"type":"user","sessionId":"c1","cwd":"/repo"}).to_string();
        assert_eq!(identity(&line), (Some("c1".into()), Some("/repo".into())));
        assert_eq!(identity(r#"{"type":"summary"}"#), (None, None));
        assert_eq!(identity("not json"), (None, None));
    }

    #[test]
    fn one_line_removes_tabs_and_control_characters() {
        assert_eq!(one_line("a\tb\u{1b}[31mc\nd"), "a b[31mc d");
    }

    #[test]
    fn timestamps_are_read_as_unix_seconds() {
        assert_eq!(unix_seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            unix_seconds("2026-11-28T21:04:41.626Z"),
            Some(1_795_899_881)
        );
        assert_eq!(unix_seconds("2024-02-29T12:00:00Z"), Some(1_709_208_000));
        for bad in [
            "",
            "yesterday",
            "2026-13-01T00:00:00Z",
            "2026-11-28",
            "2026-11-28T25:00:00Z",
        ] {
            assert_eq!(unix_seconds(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_last_message_dates_a_transcript_not_the_files_own_date() {
        let dir = std::env::temp_dir().join(format!("ring-lastmsg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c1.jsonl");
        let said = |at: &str, text: &str| {
            json!({"type":"assistant","timestamp":at,"message":{"content":[
                {"type":"text","text":text}]}})
            .to_string()
        };
        // Resuming a conversation appends bookkeeping lines; they are not activity.
        let lines = [
            said("2026-11-20T10:00:00Z", "first"),
            said("2026-11-21T10:00:00Z", "last real message"),
            json!({"type":"mode","timestamp":"2026-11-28T09:00:00Z"}).to_string(),
            json!({"type":"user","isMeta":true,"timestamp":"2026-11-28T09:00:01Z",
                "message":{"content":"injected"}})
            .to_string(),
            "not json".to_string(),
        ];
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        assert_eq!(last_message_at(&path), unix_seconds("2026-11-21T10:00:00Z"));
        // A long tail of bookkeeping after the last message is still read past.
        let padding = json!({"type":"mode","pad":"x".repeat(1_000)}).to_string();
        let long = [
            vec![said("2026-11-22T10:00:00Z", "kept")],
            vec![padding; 200],
        ]
        .concat();
        std::fs::write(&path, long.join("\n") + "\n").unwrap();
        assert_eq!(last_message_at(&path), unix_seconds("2026-11-22T10:00:00Z"));
        // No message at all, or no file: nothing.
        std::fs::write(&path, json!({"type":"mode"}).to_string()).unwrap();
        assert_eq!(last_message_at(&path), None);
        assert_eq!(last_message_at(&dir.join("missing.jsonl")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_last_thing_said_is_found_from_the_end() {
        let dir = std::env::temp_dir().join(format!("ring-lastsaid-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c1.jsonl");
        let lines = [
            json!({"type":"user","message":{"content":"go"}}).to_string(),
            json!({"type":"assistant","message":{"content":[{"type":"text","text":"Shall I?"}]}})
                .to_string(),
            // Tool output and bookkeeping after it are not what was last said.
            json!({"type":"user","message":{"content":[
                {"type":"tool_result","tool_use_id":"t","content":"ok"}]}})
            .to_string(),
            json!({"type":"mode"}).to_string(),
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();
        let last = last_said(&path).unwrap();
        assert_eq!((last.role, last.text.as_str()), (Role::Claude, "Shall I?"));
        std::fs::write(&path, json!({"type":"mode"}).to_string()).unwrap();
        assert_eq!(last_said(&path), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn roles_rank_typed_first() {
        assert!(Role::Typed < Role::Claude && Role::Claude < Role::Tool);
    }

    #[test]
    fn valid_id_follows_the_rule() {
        assert!(valid_id("7337005e-520c-4ccc-a9e5-ef64cfb55f5e"));
        assert!(valid_id(&"a".repeat(128)));
        for bad in ["../x", "a b", "a;b", "", &"a".repeat(129)] {
            assert!(!valid_id(bad), "{bad:?}");
        }
    }
}
