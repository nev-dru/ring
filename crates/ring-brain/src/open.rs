//! Acting on a conversation chosen in Search: jump to it when it is open in Ring, else resume
//! it in a new tab in its own folder. A conversation that is, or may be, live in another
//! terminal is never opened a second time without a yes.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::herdr::{Herdr, HerdrError};
use crate::live::{self, Live};
use crate::search::SearchEnv;
use crate::transcript::valid_id;

#[derive(Debug, PartialEq, Eq)]
pub enum Opened {
    /// It was open in Ring: this pane now has the focus.
    Jumped(String),
    /// It was resumed in this new pane.
    Resumed(String),
    /// The user said no.
    Declined,
    /// Nothing was opened, and why.
    Refused(String),
}

/// Enter on a `chat` row. `ask` is called only for a conversation that is, or may be, live
/// elsewhere. Every check runs now: what the row said when it was listed does not count.
pub fn open_chat(
    herdr: &Herdr,
    env: &SearchEnv,
    id: &str,
    folder: &str,
    ask: &mut dyn FnMut(&str) -> bool,
) -> Result<Opened, HerdrError> {
    // The id goes on a shell line below, so it is checked before anything else happens.
    if !valid_id(id) {
        return Ok(Opened::Refused("not a conversation id".to_string()));
    }
    let seen = herdr.observe()?;
    let here = seen
        .agents
        .iter()
        .find(|agent| agent.conversation.as_deref() == Some(id));
    if let Some(agent) = here {
        herdr.focus_pane(&agent.pane_id)?;
        return Ok(Opened::Jumped(agent.pane_id.clone()));
    }
    let outside = live::outside_sessions(&env.claude);
    let question = match live::state(id, &HashSet::new(), outside.as_ref()) {
        Live::Elsewhere => {
            Some("This conversation is open in another terminal. Open a second copy here?")
        }
        Live::Unknown => {
            Some("Could not check whether this conversation is open elsewhere. Open it here?")
        }
        Live::InRing | Live::Closed => None,
    };
    if question.is_some_and(|question| !ask(question)) {
        return Ok(Opened::Declined);
    }
    // No fallback folder: resuming somewhere else would start a different conversation.
    let path = PathBuf::from(folder);
    if !path.is_absolute() || !path.is_dir() {
        return Ok(Opened::Refused(format!(
            "its folder no longer exists: {folder}"
        )));
    }
    let pane = herdr.create_tab(&path, &tab_name(&path))?;
    herdr.run_in_pane(&pane, &format!("claude --resume {id}"))?;
    Ok(Opened::Resumed(pane))
}

/// The last part of the folder, as the new tab's name.
fn tab_name(folder: &Path) -> String {
    folder
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
pub(crate) mod tests {
    use serde_json::json;

    use super::*;
    use crate::search::tests::env;
    use crate::testing::{script, temp_dir, FakeHerdr};

    /// A fake herdr with no agents that answers `tab.create` with pane `w1:p9`.
    pub(crate) fn fake(dir: &Path) -> (FakeHerdr, Herdr) {
        let socket = dir.join("herdr.sock");
        let fake = FakeHerdr::start(socket.clone());
        fake.agents(json!([]));
        fake.spaces(json!([]));
        fake.reply(
            "tab.create",
            json!({"result": {"type": "tab_created", "tab": {"tab_id": "w1:t9"},
                "root_pane": {"pane_id": "w1:p9"}}}),
        );
        (fake, Herdr::new(socket))
    }

    /// A `claude` program whose `agents --json` lists these conversation ids.
    pub(crate) fn claude_listing(dir: &Path, ids: &[&str]) -> PathBuf {
        let sessions: Vec<_> = ids.iter().map(|id| json!({"sessionId": id})).collect();
        script(dir, "claude", &format!("echo '{}'", json!(sessions)))
    }

    struct Setup {
        dir: PathBuf,
        fake: FakeHerdr,
        herdr: Herdr,
        env: SearchEnv,
        folder: String,
    }

    fn setup(tag: &str, outside: &[&str]) -> Setup {
        let dir = temp_dir(tag);
        let (fake, herdr) = fake(&dir);
        let mut env = env(&dir);
        env.claude = claude_listing(&dir, outside);
        let folder = dir.join("billing");
        std::fs::create_dir_all(&folder).unwrap();
        Setup {
            folder: folder.to_string_lossy().into_owned(),
            dir,
            fake,
            herdr,
            env,
        }
    }

    /// Run `open_chat`, answering `answer` to any question; returns the questions asked.
    fn open(setup: &Setup, id: &str, folder: &str, answer: bool) -> (Opened, Vec<String>) {
        let mut asked = Vec::new();
        let opened = open_chat(&setup.herdr, &setup.env, id, folder, &mut |question| {
            asked.push(question.to_string());
            answer
        })
        .unwrap();
        (opened, asked)
    }

    #[test]
    fn a_conversation_open_in_ring_is_jumped_to() {
        let setup = setup("open-jump", &["c1"]);
        setup
            .fake
            .agents(json!([{"pane_id": "w1:p2", "agent_status": "idle",
            "agent_session": {"value": "c1"}}]));
        let (opened, asked) = open(&setup, "c1", &setup.folder, false);
        assert_eq!(opened, Opened::Jumped("w1:p2".into()));
        assert_eq!(
            setup.fake.requests_for("agent.focus")[0]["params"],
            json!({"target": "w1:p2"})
        );
        assert!(setup.fake.requests_for("tab.create").is_empty());
        assert!(asked.is_empty());
    }

    #[test]
    fn a_closed_conversation_is_resumed_in_its_folder() {
        let setup = setup("open-resume", &["other"]);
        let (opened, asked) = open(&setup, "c1", &setup.folder, false);
        assert_eq!(opened, Opened::Resumed("w1:p9".into()));
        assert!(asked.is_empty());
        let created = &setup.fake.requests_for("tab.create")[0]["params"];
        assert_eq!(created["cwd"], json!(setup.folder));
        assert_eq!(created["focus"], json!(true));
        assert_eq!(
            setup.fake.requests_for("pane.send_input")[0]["params"],
            json!({"pane_id": "w1:p9", "text": "claude --resume c1", "keys": ["Enter"]})
        );
        let methods: Vec<_> = setup
            .fake
            .requests()
            .iter()
            .map(|request| request["method"].as_str().unwrap().to_string())
            .filter(|method| method == "tab.create" || method == "pane.send_input")
            .collect();
        assert_eq!(methods, ["tab.create", "pane.send_input"]);
    }

    #[test]
    fn a_conversation_open_elsewhere_asks_first() {
        let setup = setup("open-ask", &["c1"]);
        let (opened, asked) = open(&setup, "c1", &setup.folder, false);
        assert_eq!(opened, Opened::Declined);
        assert_eq!(
            asked,
            ["This conversation is open in another terminal. Open a second copy here?"]
        );
        assert!(setup.fake.requests_for("tab.create").is_empty());
        let (opened, asked) = open(&setup, "c1", &setup.folder, true);
        assert_eq!(opened, Opened::Resumed("w1:p9".into()));
        assert_eq!(asked.len(), 1);
    }

    #[test]
    fn the_check_runs_at_enter_not_at_listing() {
        let mut setup = setup("open-enter", &[]);
        let marker = setup.dir.join("called");
        setup.env.claude = script(
            &setup.dir,
            "claude",
            &format!(
                "if [ -f '{0}' ]; then echo '[{{\"sessionId\":\"c1\"}}]'; else touch '{0}'; echo '[]'; fi",
                marker.display()
            ),
        );
        // When the rows were listed, nothing was live.
        let listed = crate::live::outside_sessions(&setup.env.claude).unwrap();
        assert!(listed.is_empty());
        let (opened, asked) = open(&setup, "c1", &setup.folder, false);
        assert_eq!(opened, Opened::Declined);
        assert_eq!(asked.len(), 1);
    }

    #[test]
    fn a_failed_check_asks_too() {
        let mut setup = setup("open-failed", &[]);
        setup.env.claude = PathBuf::from("/nonexistent/claude");
        let (opened, asked) = open(&setup, "c1", &setup.folder, false);
        assert_eq!(opened, Opened::Declined);
        assert_eq!(
            asked,
            ["Could not check whether this conversation is open elsewhere. Open it here?"]
        );
    }

    #[test]
    fn a_missing_folder_is_refused() {
        let setup = setup("open-gone", &[]);
        let (opened, _) = open(&setup, "c1", "/nonexistent/x", true);
        assert_eq!(
            opened,
            Opened::Refused("its folder no longer exists: /nonexistent/x".into())
        );
        // A file is not a folder, and neither is an empty or relative path.
        std::fs::write(setup.dir.join("file"), "").unwrap();
        let file = setup.dir.join("file").to_string_lossy().into_owned();
        for folder in [file.as_str(), "", "billing"] {
            assert!(matches!(
                open(&setup, "c1", folder, true).0,
                Opened::Refused(_)
            ));
        }
        assert!(setup.fake.requests_for("tab.create").is_empty());
    }

    #[test]
    fn a_bad_id_never_reaches_herdr() {
        let setup = setup("open-bad", &[]);
        let (opened, asked) = open(&setup, "c1; rm -rf ~", &setup.folder, true);
        assert_eq!(opened, Opened::Refused("not a conversation id".into()));
        assert!(asked.is_empty());
        assert!(setup.fake.requests().is_empty());
    }

    #[test]
    fn the_new_tab_is_named_after_the_folder() {
        let setup = setup("open-label", &[]);
        open(&setup, "c1", &setup.folder, true);
        assert_eq!(
            setup.fake.requests_for("tab.create")[0]["params"]["label"],
            json!("billing")
        );
    }

    #[test]
    fn a_tab_reply_without_a_pane_is_an_error() {
        let setup = setup("open-nopane", &[]);
        setup
            .fake
            .reply("tab.create", json!({"result": {"type": "tab_created"}}));
        let result = open_chat(&setup.herdr, &setup.env, "c1", &setup.folder, &mut |_| true);
        assert!(matches!(result, Err(HerdrError::Protocol(_))), "{result:?}");
        assert!(setup.fake.requests_for("pane.send_input").is_empty());
    }
}
