//! Find: rows for what is open in Ring right now. Each word of a term is looked for in names
//! and folders, then group names and descriptions, then the conversation's card, then the text
//! on screen. A pane is a row when every word is somewhere in it, and the last of those places
//! that was needed decides what the row shows.
//!
//! Rows are in herdr's own order (spaces, then tabs, then panes). The sidebar's grouped order
//! is drawn inside the fork and is not available to the brain.

use std::path::Path;

use crate::herdr::{Herdr, HerdrError, OpenPane};
use crate::hook::load_card;
use crate::ledger::{group_key, Ledger};
use crate::paths::Paths;
use crate::search::{parallel_map, snippet, words, SNIPPET};
use crate::transcript::one_line;

/// What one piece of a row is, so the popup can colour it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Part {
    /// `<space> › <tab>`.
    Place,
    Title,
    /// The agent and its status; holds the status.
    Agent(String),
    Group,
    Folder,
    /// What matched, such as `on screen:`; the text after it follows one space later.
    Label,
    Text,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub pane_id: String,
    pub folder: String,
    /// The row as plain text.
    pub display: String,
    /// The same row in pieces. Every piece is one safe line.
    pub parts: Vec<(Part, String)>,
}

/// The pieces as one line: two spaces between them, one after a label.
fn joined(parts: &[(Part, String)]) -> String {
    let mut line = String::new();
    for (index, (_, text)) in parts.iter().enumerate() {
        if index > 0 {
            let after_label = parts[index - 1].0 == Part::Label;
            line.push_str(if after_label { " " } else { "  " });
        }
        line.push_str(text);
    }
    line
}

/// How many lines of a pane's screen are searched.
pub const SCREEN_LINES: u32 = 300;

/// Every open pane when `term` is empty, else the panes that hold every word of `term`. A term
/// with no word of two characters or more finds nothing.
pub fn found(
    herdr: &Herdr,
    paths: &Paths,
    home: &Path,
    term: &str,
) -> Result<Vec<Found>, HerdrError> {
    let term = term.trim();
    let lower: Vec<String> = words(term).iter().map(|word| word.to_lowercase()).collect();
    if lower.is_empty() && !term.is_empty() {
        return Ok(Vec::new());
    }
    let panes = herdr.open_panes()?;
    let look = Look {
        paths,
        home,
        ledger: read_ledger(&paths.ledger),
        term,
        words: lower,
    };
    if term.is_empty() {
        return Ok(panes
            .iter()
            .map(|pane| row(pane, look.names(pane)))
            .collect());
    }
    // The screen is read only for the panes with a word that nothing cheaper held.
    let cheap: Vec<Cheap> = panes.iter().map(|pane| look.without_screen(pane)).collect();
    let unmatched: Vec<(&OpenPane, &Cheap)> = panes
        .iter()
        .zip(&cheap)
        .filter(|(_, cheap)| !cheap.left.is_empty())
        .collect();
    let mut screens = parallel_map(&unmatched, |(pane, cheap)| {
        look.on_screen(herdr, pane, &cheap.left)
    })
    .into_iter();
    Ok(panes
        .iter()
        .zip(&cheap)
        .filter_map(|(pane, cheap)| {
            let shown = match cheap.left.is_empty() {
                true => cheap.shown.clone(),
                false => screens.next().flatten()?,
            };
            Some(row(pane, shown))
        })
        .collect())
}

/// The ledger, read without `ledger::load`, which renames a damaged file. A missing or
/// unreadable ledger means no groups.
fn read_ledger(path: &Path) -> Option<Ledger> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

fn row(pane: &OpenPane, shown: Vec<(Part, String)>) -> Found {
    let place = format!("{} › {}", one_line(&pane.space), one_line(&pane.tab));
    let mut parts = vec![(Part::Place, place)];
    parts.extend(shown);
    Found {
        pane_id: pane.pane_id.clone(),
        folder: pane.cwd.clone(),
        display: joined(&parts),
        parts,
    }
}

/// One search over the open panes.
struct Look<'a> {
    paths: &'a Paths,
    home: &'a Path,
    ledger: Option<Ledger>,
    term: &'a str,
    /// The term's words, lowercase.
    words: Vec<String>,
}

/// Some of the wanted words, and the row for the place that holds them.
type Held = (Vec<usize>, Vec<(Part, String)>);

/// What a pane's names, group and card gave: what the row shows so far, and the words (as
/// places in `Look::words`) that none of them holds.
struct Cheap {
    shown: Vec<(Part, String)>,
    left: Vec<usize>,
}

impl Look<'_> {
    /// Those of the words `wanted` that `text` holds.
    fn held(&self, text: &str, wanted: &[usize]) -> Vec<usize> {
        let lower = text.to_lowercase();
        wanted
            .iter()
            .copied()
            .filter(|word| lower.contains(&self.words[*word]))
            .collect()
    }

    /// The pane's group: its conversation's, else its space's. The name and the description.
    fn group(&self, pane: &OpenPane) -> Option<(String, Option<String>)> {
        let ledger = self.ledger.as_ref()?;
        let of_conversation = pane
            .conversation
            .as_ref()
            .and_then(|id| ledger.conversations.get(id)?.group.clone());
        let name =
            of_conversation.or_else(|| ledger.spaces.get(&pane.workspace_id)?.group.clone())?;
        Some(match ledger.groups.get(&group_key(&name)) {
            Some(entry) => (entry.label.clone(), entry.note.clone()),
            None => (name, None),
        })
    }

    /// The folder with `~` for the home folder.
    fn short_folder(&self, cwd: &str) -> String {
        match Path::new(cwd).strip_prefix(self.home) {
            Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
            Ok(rest) => format!("~/{}", rest.display()),
            Err(_) => cwd.to_string(),
        }
    }

    /// What a row shows when nothing more specific matched: the title, the agent and its
    /// status, the group, the folder.
    fn names(&self, pane: &OpenPane) -> Vec<(Part, String)> {
        let status = pane.status.clone().unwrap_or_default();
        let agent = pane
            .agent
            .as_ref()
            .map(|agent| (Part::Agent(status.clone()), format!("{agent} {status}")));
        let group = self
            .group(pane)
            .map(|(name, _)| (Part::Group, format!("[{name}]")));
        [
            Some((Part::Title, pane.title.clone())),
            agent,
            group,
            Some((Part::Folder, self.short_folder(&pane.cwd))),
        ]
        .into_iter()
        .flatten()
        .map(|(part, text)| (part, one_line(&text)))
        .filter(|(_, text)| !text.is_empty())
        .collect()
    }

    /// Each word is looked for in the names, then the group, then the card. The row shows the
    /// last of those that held a word the ones before it did not.
    fn without_screen(&self, pane: &OpenPane) -> Cheap {
        let every: Vec<usize> = (0..self.words.len()).collect();
        // One word never spans two lines, so the names can be looked through as one text.
        let names = [&*pane.space, &*pane.tab, &*pane.title, &*pane.cwd].join("\n");
        let mut cheap = Cheap {
            left: without(&every, &self.held(&names, &every)),
            shown: self.names(pane),
        };
        for place in [Self::in_group, Self::in_card] {
            if cheap.left.is_empty() {
                break;
            }
            if let Some((held, shown)) = place(self, pane, &cheap.left) {
                cheap.left = without(&cheap.left, &held);
                cheap.shown = shown;
            }
        }
        cheap
    }

    /// Those of `wanted` that the group's name or description holds, and the group's row.
    fn in_group(&self, pane: &OpenPane, wanted: &[usize]) -> Option<Held> {
        let (name, note) = self.group(pane)?;
        let described = match &note {
            Some(note) => format!("{name} — {note}"),
            None => name.clone(),
        };
        let held = self.held(&format!("{name}\n{}", note.unwrap_or_default()), wanted);
        (!held.is_empty()).then(|| (held, labelled("group:", one_line(&described))))
    }

    /// Those of `wanted` that the card holds, and the card's line that holds the most of them:
    /// the first such line.
    fn in_card(&self, pane: &OpenPane, wanted: &[usize]) -> Option<Held> {
        let card = load_card(self.paths, pane.conversation.as_deref()?)?.card;
        let fields = [
            ("Task:", card.task),
            ("Result:", card.result),
            ("State:", card.state),
            ("You:", card.you),
        ];
        let (mut every, mut best) = (Vec::new(), None::<(usize, &str, &str)>);
        for (field, value) in &fields {
            let Some(value) = value.as_deref() else {
                continue;
            };
            let held = self.held(value, wanted);
            if best.is_none_or(|(most, _, _)| held.len() > most) && !held.is_empty() {
                best = Some((held.len(), field, value));
            }
            every.extend(held);
        }
        let (_, field, value) = best?;
        Some((every, labelled(field, snippet(value, self.term, SNIPPET))))
    }

    /// The line on the pane's screen that holds the most of the words `wanted`: the last such
    /// line. `None` unless every one of them is somewhere on the screen. A screen that cannot
    /// be read holds nothing.
    fn on_screen(
        &self,
        herdr: &Herdr,
        pane: &OpenPane,
        wanted: &[usize],
    ) -> Option<Vec<(Part, String)>> {
        let screen = herdr.screen(&pane.pane_id, SCREEN_LINES).ok()?;
        let (mut left, mut best) = (wanted.to_vec(), None::<(usize, &str)>);
        for line in screen.lines() {
            let held = self.held(line, wanted);
            if !held.is_empty() && best.is_none_or(|(most, _)| held.len() >= most) {
                best = Some((held.len(), line));
            }
            left = without(&left, &held);
        }
        let (_, line) = best.filter(|_| left.is_empty())?;
        Some(labelled("on screen:", snippet(line, self.term, SNIPPET)))
    }
}

/// `all` without `gone`.
fn without(all: &[usize], gone: &[usize]) -> Vec<usize> {
    all.iter()
        .copied()
        .filter(|word| !gone.contains(word))
        .collect()
}

/// What matched, then the text that matched.
fn labelled(label: &str, text: String) -> Vec<(Part, String)> {
    vec![(Part::Label, label.to_string()), (Part::Text, text)]
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::json;

    use super::*;
    use crate::card::Card;
    use crate::hook::SavedCard;
    use crate::ledger::{GroupEntry, Ledger, SpaceEntry};
    use crate::paths::paths_from;
    use crate::testing::{temp_dir, FakeHerdr};

    pub(crate) struct Open {
        pub fake: FakeHerdr,
        pub herdr: Herdr,
        pub paths: Paths,
    }

    /// Two spaces and three panes, listed by herdr out of order; one agent with conversation
    /// `c1`; the space `w1` in group `acme`; a card for `c1`.
    pub(crate) fn open(tag: &str) -> Open {
        let dir = temp_dir(tag);
        let paths = paths_from(Some(dir.to_str().unwrap()), "/home/me", "t");
        let fake = FakeHerdr::start(paths.socket.clone());
        fake.agents(json!([]));
        fake.spaces(json!([{"workspace_id": "w1", "label": "api"},
            {"workspace_id": "w2", "label": "web"}]));
        fake.tabs(json!([
            {"tab_id": "w1:t1", "workspace_id": "w1", "label": "billing"},
            {"tab_id": "w1:t2", "workspace_id": "w1", "label": "notes"},
            {"tab_id": "w2:t1", "workspace_id": "w2", "label": "main"}]));
        fake.panes(json!([
            {"pane_id": "w2:p1", "workspace_id": "w2", "tab_id": "w2:t1", "cwd": "/home/me/dev/web"},
            {"pane_id": "w1:p2", "workspace_id": "w1", "tab_id": "w1:t2", "cwd": "/tmp/x",
                "title": "vim\ttodo\u{1b}[2J"},
            {"pane_id": "w1:p1", "workspace_id": "w1", "tab_id": "w1:t1", "cwd": "/repo",
                "foreground_cwd": "/home/me/dev/api", "agent": "claude",
                "agent_status": "idle", "agent_session": {"value": "c1"}}]));
        fake.screen("w2:p1", "$ make test\nerror: missing token\n$ ");
        fake.screen("w1:p2", "nothing to see");
        fake.screen("w1:p1", "the billing run is done");
        let mut ledger = Ledger::default();
        ledger.spaces.insert(
            "w1".into(),
            SpaceEntry {
                label: "api".into(),
                group: Some("Acme".into()),
                note: None,
                ..SpaceEntry::default()
            },
        );
        ledger.groups.insert(
            "acme".into(),
            GroupEntry {
                label: "Acme".into(),
                note: Some("client migration".into()),
            },
        );
        std::fs::create_dir_all(&paths.cards_dir).unwrap();
        std::fs::write(&paths.ledger, serde_json::to_string(&ledger).unwrap()).unwrap();
        let card = SavedCard {
            at: 1,
            card: Card {
                task: Some("Move invoice totals".into()),
                result: Some("Wrote the script".into()),
                state: Some("Needs you".into()),
                you: Some("Approve the migration before it runs".into()),
                last_line: None,
            },
            message: String::new(),
            transcript_path: None,
        };
        std::fs::write(
            paths.cards_dir.join("c1.json"),
            serde_json::to_string(&card).unwrap(),
        )
        .unwrap();
        Open {
            herdr: Herdr::new(paths.socket.clone()),
            fake,
            paths,
        }
    }

    fn find(open: &Open, term: &str) -> Vec<Found> {
        found(&open.herdr, &open.paths, Path::new("/home/me"), term).unwrap()
    }

    fn panes(found: &[Found]) -> Vec<&str> {
        found.iter().map(|row| row.pane_id.as_str()).collect()
    }

    fn read_panes(open: &Open) -> Vec<String> {
        let mut read: Vec<String> = open
            .fake
            .requests_for("pane.read")
            .iter()
            .map(|request| request["params"]["pane_id"].as_str().unwrap().to_string())
            .collect();
        read.sort();
        read
    }

    #[test]
    fn an_empty_term_lists_every_pane_in_herdrs_order() {
        let open = open("find-all");
        let rows = find(&open, "");
        assert_eq!(panes(&rows), ["w1:p1", "w1:p2", "w2:p1"]);
        assert_eq!(
            rows[0].display,
            "api › billing  claude idle  [Acme]  ~/dev/api"
        );
        assert_eq!(rows[0].folder, "/home/me/dev/api");
        assert_eq!(rows[2].display, "web › main  ~/dev/web");
        assert!(read_panes(&open).is_empty());
    }

    #[test]
    fn a_term_matches_names_and_folders() {
        let open = open("find-name");
        let rows = find(&open, "BILLING");
        assert_eq!(panes(&rows), ["w1:p1"]);
        assert!(rows[0].display.starts_with("api › billing  claude"));
        // The other two panes had nothing else to match, so only their screens were read.
        assert_eq!(read_panes(&open), ["w1:p2", "w2:p1"]);
        assert_eq!(panes(&find(&open, "dev/web")), ["w2:p1"]);
    }

    #[test]
    fn a_term_matches_a_group_name_or_description() {
        let open = open("find-group");
        let rows = find(&open, "migration");
        // Both panes of the space are in the group; the card of `c1` holds the word too, but
        // the group comes first.
        assert_eq!(panes(&rows), ["w1:p1", "w1:p2"]);
        for row in &rows {
            assert!(
                row.display.ends_with("group: Acme — client migration"),
                "{}",
                row.display
            );
        }
        assert_eq!(panes(&find(&open, "acme")), ["w1:p1", "w1:p2"]);
    }

    #[test]
    fn a_term_matches_the_card() {
        let open = open("find-card");
        let rows = find(&open, "approve");
        assert_eq!(panes(&rows), ["w1:p1"]);
        assert_eq!(
            rows[0].display,
            "api › billing  You: Approve the migration before it runs"
        );
        assert!(find(&open, "invoice")[0]
            .display
            .ends_with("Task: Move invoice totals"));
    }

    #[test]
    fn a_term_matches_text_on_screen() {
        let open = open("find-screen");
        let rows = find(&open, "Missing Token");
        assert_eq!(panes(&rows), ["w2:p1"]);
        assert_eq!(
            rows[0].display,
            "web › main  on screen: error: missing token"
        );
        assert_eq!(read_panes(&open), ["w1:p1", "w1:p2", "w2:p1"]);
        let request = &open.fake.requests_for("pane.read")[0]["params"];
        assert_eq!(request["source"], json!("recent"));
        assert_eq!(request["lines"], json!(SCREEN_LINES));
    }

    #[test]
    fn names_win_over_screen_text() {
        let open = open("find-both");
        // `billing` is the tab's name and is on that pane's screen.
        let rows = find(&open, "billing");
        assert_eq!(panes(&rows), ["w1:p1"]);
        assert!(
            !rows[0].display.contains("on screen"),
            "{}",
            rows[0].display
        );
        assert!(!read_panes(&open).contains(&"w1:p1".to_string()));
    }

    #[test]
    fn several_words_may_be_in_different_places() {
        let open = open("find-words");
        // `web` is the space's name and `token` is on that pane's screen.
        let rows = find(&open, "token  WEB");
        assert_eq!(panes(&rows), ["w2:p1"]);
        assert_eq!(
            rows[0].display,
            "web › main  on screen: error: missing token"
        );
        // `acme` is the group and `approve` is in the card; the card was needed last.
        let rows = find(&open, "acme approve");
        assert_eq!(panes(&rows), ["w1:p1"]);
        assert!(
            rows[0]
                .display
                .ends_with("You: Approve the migration before it runs"),
            "{}",
            rows[0].display
        );
        // Every word must be somewhere in the pane.
        assert_eq!(find(&open, "web zebra"), vec![]);
        assert_eq!(find(&open, "acme token"), vec![]);
        // The line on screen that holds the most of the words is shown.
        assert!(find(&open, "make error token")[0]
            .display
            .ends_with("on screen: error: missing token"));
        // A word of one character is left out: the next word is still being typed.
        assert_eq!(panes(&find(&open, "billing x")), ["w1:p1"]);
    }

    #[test]
    fn words_in_the_names_need_no_screen() {
        let open = open("find-inname");
        // Both words are in the names of `w1:p1`, so its screen is not read.
        assert_eq!(panes(&find(&open, "api billing")), ["w1:p1"]);
        assert_eq!(read_panes(&open), ["w1:p2", "w2:p1"]);
    }

    #[test]
    fn a_one_character_term_finds_nothing() {
        let open = open("find-one");
        assert_eq!(find(&open, "a"), vec![]);
        assert!(read_panes(&open).is_empty());
    }

    #[test]
    fn rows_are_one_safe_line() {
        let open = open("find-safe");
        let rows = find(&open, "vim");
        assert_eq!(panes(&rows), ["w1:p2"]);
        assert_eq!(rows[0].display, "api › notes  vim todo[2J  [Acme]  /tmp/x");
    }

    #[test]
    fn an_unreadable_ledger_means_no_groups() {
        let open = open("find-ledger");
        std::fs::write(&open.paths.ledger, "not json").unwrap();
        let rows = find(&open, "");
        assert_eq!(rows.len(), 3);
        assert!(!rows[0].display.contains("Acme"));
        assert_eq!(
            std::fs::read_to_string(&open.paths.ledger).unwrap(),
            "not json"
        );
        let files = std::fs::read_dir(&open.paths.config_dir).unwrap().count();
        // The ledger, the cards folder and the sessions folder: nothing was renamed or added.
        assert_eq!(files, 3);
    }

    #[test]
    fn a_screen_that_cannot_be_read_is_empty() {
        let open = open("find-noscr");
        open.fake.reply(
            "pane.read w2:p1",
            json!({"error": {"code": "pane_not_found", "message": "gone"}}),
        );
        assert_eq!(find(&open, "missing token"), vec![]);
    }

    #[test]
    fn no_herdr_is_an_error() {
        let open = open("find-gone");
        open.fake.stop();
        let result = found(&open.herdr, &open.paths, Path::new("/home/me"), "");
        assert_eq!(result, Err(HerdrError::NotRunning));
    }
}
