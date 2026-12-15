//! What the brain remembers between restarts, and how it is kept on disk.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::model::{Lane, Status};

pub const VERSION: u32 = 1;
pub const NAME_MAX: usize = 40;
pub const NOTE_MAX: usize = 80;
const UNGROUPED: &str = "ungrouped";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Conversation {
    /// Unix seconds since it started waiting; `None` when it is not waiting.
    pub waiting_since: Option<u64>,
    pub lane: Option<Lane>,
    /// Looked at since it started waiting, but not answered.
    pub seen: bool,
    /// It existed before Ring watched it. The sweep owns it; the queue leaves it alone.
    pub backlog: bool,
    /// (local day number, status at the time) of the last skip.
    pub skipped_on: Option<(i64, Status)>,
    /// The group's name as displayed.
    pub group: Option<String>,
    /// The group description this row last showed, to tell an edit from a stale token.
    pub note: Option<String>,
    pub last_status: Option<Status>,
    /// Unix seconds when the daemon first saw the current or last working run. A card saved
    /// before it is from an earlier turn.
    pub working_since: Option<u64>,
    /// The wait was started by a permission prompt, in the middle of a turn. No saved card
    /// speaks for it until the conversation works again or its turn ends.
    pub prompted: bool,
    /// It had a tab open in Ring the last time the daemon looked.
    pub present: bool,
    /// Unix seconds since its tab was last missing while Ring had other tabs; after a while
    /// that is a closed tab.
    pub gone_since: Option<u64>,
    /// Unix seconds when the user last moved into it. Among the waiting chats already looked
    /// at, the one visited longest ago is next, so "next" goes round them all.
    pub visited_at: Option<u64>,
    /// The local day number when the sweep last dealt with it.
    pub swept_on: Option<i64>,
    /// The tags token this row last showed or was given: `name#colour` pairs.
    pub tags: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SpaceEntry {
    pub label: String,
    pub group: Option<String>,
    /// The group description this row last showed.
    pub note: Option<String>,
    /// The tags token this row last showed or was given: `name#colour` pairs.
    pub tags: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GroupEntry {
    pub label: String,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ledger {
    pub version: u32,
    /// Keyed by conversation id, or `pane:<pane id>` until the id is known.
    pub conversations: BTreeMap<String, Conversation>,
    /// Keyed by workspace id.
    pub spaces: BTreeMap<String, SpaceEntry>,
    /// Keyed by lowercased group name.
    pub groups: BTreeMap<String, GroupEntry>,
    pub current: Option<String>,
    pub previous: Option<String>,
    /// The local day number and the conversations the sweep dealt with on it: kept, moved,
    /// gone to, or closed. The day's batch is what is left of the limit.
    pub swept_today: Option<(i64, std::collections::BTreeSet<String>)>,
    /// The colour of each tag, as a place in the sidebar's palette, keyed by lowercased name.
    /// A tag keeps its colour when no row has it any more, so it looks the same next time.
    pub tag_colours: BTreeMap<String, u8>,
}

impl Default for Ledger {
    fn default() -> Self {
        Ledger {
            version: VERSION,
            conversations: BTreeMap::new(),
            spaces: BTreeMap::new(),
            groups: BTreeMap::new(),
            current: None,
            previous: None,
            swept_today: None,
            tag_colours: BTreeMap::new(),
        }
    }
}

/// Read the ledger. Never fails: a missing file is an empty ledger, and a file that cannot be
/// read as a ledger is set aside under a new name so nothing is lost.
pub fn load(path: &Path) -> Ledger {
    let Ok(text) = std::fs::read_to_string(path) else {
        if path.exists() {
            set_aside(path);
        }
        return Ledger::default();
    };
    match serde_json::from_str::<Ledger>(&text) {
        Ok(ledger) => ledger,
        Err(_) => {
            set_aside(path);
            Ledger::default()
        }
    }
}

/// Keep an unreadable ledger beside the real one as `<name>.corrupt-<unix seconds>`.
fn set_aside(path: &Path) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".corrupt-{stamp}"));
    let _ = std::fs::rename(path, path.with_file_name(name));
}

/// Write the ledger by writing a temporary file and renaming it over the target.
pub fn save(ledger: &Ledger, path: &Path) -> io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    let temporary = path.with_file_name(name);
    let text = serde_json::to_string_pretty(ledger).map_err(io::Error::other)?;
    let mut file = std::fs::File::create(&temporary)?;
    file.write_all(text.as_bytes())?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    std::fs::rename(&temporary, path)
}

/// Bring in the groups the interim Python driver saved. Returns how many rows were imported.
///
/// Its keys are `space:<workspace id>` and `agent:<conversation id or pane id>`; its values are
/// either `{"group": ..., "note": ...}` or, in older files, the group name alone.
pub fn import_interim(ledger: &mut Ledger, interim_json: &str) -> usize {
    let Ok(rows) = serde_json::from_str::<BTreeMap<String, serde_json::Value>>(interim_json) else {
        return 0;
    };
    let mut imported = 0;
    for (key, value) in rows {
        let (group, note) = match &value {
            serde_json::Value::String(group) => (group.as_str(), None),
            other => (
                other
                    .get("group")
                    .and_then(|group| group.as_str())
                    .unwrap_or(""),
                other.get("note").and_then(|note| note.as_str()),
            ),
        };
        let Some(group) = normalize_name(group) else {
            continue;
        };
        if let Some(workspace_id) = key.strip_prefix("space:") {
            ledger
                .spaces
                .entry(workspace_id.to_string())
                .or_default()
                .group = Some(group.clone());
        } else if let Some(agent) = key.strip_prefix("agent:") {
            // A pane id contains a colon; a conversation id does not.
            let key = if agent.contains(':') {
                format!("pane:{agent}")
            } else {
                agent.to_string()
            };
            ledger.conversations.entry(key).or_default().group = Some(group.clone());
        } else {
            continue;
        }
        let entry = ledger
            .groups
            .entry(group_key(&group))
            .or_insert_with(|| GroupEntry {
                label: group.clone(),
                note: None,
            });
        if entry.note.is_none() {
            entry.note = note.and_then(normalize_note);
        }
        imported += 1;
    }
    imported
}

fn squeeze(input: &str, max_chars: usize) -> Option<String> {
    let squeezed = input.split_whitespace().collect::<Vec<_>>().join(" ");
    let capped: String = squeezed.chars().take(max_chars).collect();
    let capped = capped.trim_end().to_string();
    (!capped.is_empty()).then_some(capped)
}

/// A group name: trimmed, inner whitespace squeezed, capped. `None` when empty or reserved.
pub fn normalize_name(input: &str) -> Option<String> {
    squeeze(input, NAME_MAX).filter(|name| !name.eq_ignore_ascii_case(UNGROUPED))
}

/// A group description: one line, capped. `None` when empty.
pub fn normalize_note(input: &str) -> Option<String> {
    squeeze(input, NOTE_MAX)
}

/// The key under which a group is stored: its name without letter case.
pub fn group_key(name: &str) -> String {
    name.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "ring-ledger-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample() -> Ledger {
        let mut ledger = Ledger::default();
        ledger.conversations.insert(
            "c1".into(),
            Conversation {
                waiting_since: Some(100),
                lane: Some(Lane::Quick),
                seen: true,
                skipped_on: Some((7, Status::Blocked)),
                group: Some("Billing".into()),
                last_status: Some(Status::Blocked),
                ..Conversation::default()
            },
        );
        ledger.spaces.insert(
            "w1".into(),
            SpaceEntry {
                label: "api".into(),
                group: Some("Billing".into()),
                note: Some("Q4".into()),
                ..SpaceEntry::default()
            },
        );
        ledger.groups.insert(
            "billing".into(),
            GroupEntry {
                label: "Billing".into(),
                note: Some("Q4".into()),
            },
        );
        ledger.current = Some("c1".into());
        ledger
    }

    #[test]
    fn missing_file_loads_an_empty_version_1_ledger() {
        let dir = temp_dir("missing");
        let ledger = load(&dir.join("ledger.json"));
        assert_eq!(ledger, Ledger::default());
        assert_eq!(ledger.version, 1);
    }

    #[test]
    fn save_then_load_round_trips() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("ledger.json");
        save(&sample(), &path).unwrap();
        assert_eq!(load(&path), sample());
    }

    #[test]
    fn save_replaces_the_file_atomically() {
        let dir = temp_dir("atomic");
        let path = dir.join("ledger.json");
        save(&Ledger::default(), &path).unwrap();
        save(&sample(), &path).unwrap();
        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["ledger.json"]);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(serde_json::from_str::<serde_json::Value>(&text).is_ok());
    }

    #[test]
    fn corrupt_file_is_set_aside_and_loading_returns_empty() {
        for (tag, bytes) in [("half", "{\"version\":1,\"conv"), ("empty", "")] {
            let dir = temp_dir(tag);
            let path = dir.join("ledger.json");
            std::fs::write(&path, bytes).unwrap();
            assert_eq!(load(&path), Ledger::default());
            let kept: Vec<_> = std::fs::read_dir(&dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            assert_eq!(kept.len(), 1, "{kept:?}");
            assert!(kept[0].starts_with("ledger.json.corrupt-"), "{kept:?}");
            assert_eq!(std::fs::read_to_string(dir.join(&kept[0])).unwrap(), bytes);
        }
    }

    #[test]
    fn unknown_fields_are_ignored_and_missing_fields_default() {
        let dir = temp_dir("fields");
        let path = dir.join("ledger.json");
        std::fs::write(
            &path,
            r#"{"version":1,"conversations":{"c":{}},"future":true}"#,
        )
        .unwrap();
        let ledger = load(&path);
        assert_eq!(ledger.conversations["c"], Conversation::default());
        assert!(ledger.groups.is_empty());
    }

    #[test]
    fn names_and_notes_follow_plan_one_rules() {
        assert_eq!(normalize_name("  Q4   launch "), Some("Q4 launch".into()));
        assert_eq!(normalize_name(""), None);
        assert_eq!(normalize_name("   "), None);
        assert_eq!(normalize_name("Ungrouped"), None);
        assert_eq!(normalize_name(&"x".repeat(60)).unwrap().chars().count(), 40);
        assert_eq!(normalize_note(" due\nFriday "), Some("due Friday".into()));
        assert_eq!(normalize_note(""), None);
        assert_eq!(
            normalize_note(&"y".repeat(200)).unwrap().chars().count(),
            80
        );
    }

    #[test]
    fn interim_ledger_imports_groups_and_notes() {
        let mut ledger = Ledger::default();
        let imported = import_interim(
            &mut ledger,
            r#"{"space:w1":{"group":"demo","note":"plan one"},"agent:abc-123":{"group":"demo","note":null},"agent:w1:p1":"old"}"#,
        );
        assert_eq!(imported, 3);
        assert_eq!(ledger.spaces["w1"].group.as_deref(), Some("demo"));
        assert_eq!(
            ledger.conversations["abc-123"].group.as_deref(),
            Some("demo")
        );
        assert_eq!(
            ledger.conversations["pane:w1:p1"].group.as_deref(),
            Some("old")
        );
        assert_eq!(
            ledger.groups["demo"],
            GroupEntry {
                label: "demo".into(),
                note: Some("plan one".into())
            }
        );
        assert!(ledger.groups.contains_key("old"));

        let mut untouched = Ledger::default();
        assert_eq!(import_interim(&mut untouched, "not json"), 0);
        assert_eq!(untouched, Ledger::default());
    }
}
