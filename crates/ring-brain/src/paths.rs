//! Where Ring keeps things. Ring's build of herdr uses the folder name `ring`, so the brain
//! looks in the same place.

use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    pub config_dir: PathBuf,
    /// herdr's API socket for the session.
    pub socket: PathBuf,
    pub ledger: PathBuf,
    /// Held by the one daemon allowed per session.
    pub lock: PathBuf,
    /// One JSON object per line: waiting, answered, skipped.
    pub events: PathBuf,
    /// The interim Python driver's ledger, imported once.
    pub interim: PathBuf,
    /// The saved cards, one file per conversation; the hooks write here.
    pub cards_dir: PathBuf,
    /// Markers: `<session id>` exists once a session has been handed the contract.
    pub contract_dir: PathBuf,
    /// Claude Code's transcripts, `~/.claude/projects`. Only read.
    pub projects_dir: PathBuf,
}

/// Paths for `session`, from `$XDG_CONFIG_HOME` or `$HOME`.
pub fn paths(session: &str) -> Paths {
    paths_from(
        std::env::var("XDG_CONFIG_HOME").ok().as_deref(),
        &std::env::var("HOME").unwrap_or_default(),
        session,
    )
}

pub fn paths_from(xdg_config_home: Option<&str>, home: &str, session: &str) -> Paths {
    let config_dir = match xdg_config_home.filter(|dir| !dir.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("ring"),
        None => PathBuf::from(home).join(".config").join("ring"),
    };
    // herdr keeps its default session at the top of the folder and named ones underneath.
    let socket = if session == "default" {
        config_dir.join("herdr.sock")
    } else {
        config_dir.join("sessions").join(session).join("herdr.sock")
    };
    // Each session has its own daemon, so each has its own ledger and event log. The usual
    // session, `ring`, keeps the plain names.
    let suffix = if session == "ring" {
        String::new()
    } else {
        format!("-{session}")
    };
    Paths {
        socket,
        ledger: config_dir.join(format!("ledger{suffix}.json")),
        lock: config_dir.join(format!("ring-daemon-{session}.lock")),
        events: config_dir.join(format!("events{suffix}.jsonl")),
        interim: config_dir.join("ledger-interim.json"),
        cards_dir: config_dir.join("cards"),
        contract_dir: config_dir.join("contract"),
        projects_dir: PathBuf::from(home).join(".claude").join("projects"),
        config_dir,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_honour_xdg_config_home() {
        let paths = paths_from(Some("/tmp/x"), "/Users/me", "demo");
        assert_eq!(paths.config_dir, PathBuf::from("/tmp/x/ring"));
        assert_eq!(
            paths.socket,
            PathBuf::from("/tmp/x/ring/sessions/demo/herdr.sock")
        );
        assert_eq!(paths.ledger, PathBuf::from("/tmp/x/ring/ledger-demo.json"));
        assert_eq!(paths.events, PathBuf::from("/tmp/x/ring/events-demo.jsonl"));
        assert_eq!(
            paths.interim,
            PathBuf::from("/tmp/x/ring/ledger-interim.json")
        );
        assert_eq!(
            paths.lock,
            PathBuf::from("/tmp/x/ring/ring-daemon-demo.lock")
        );
        assert_eq!(paths.cards_dir, PathBuf::from("/tmp/x/ring/cards"));
        assert_eq!(paths.contract_dir, PathBuf::from("/tmp/x/ring/contract"));
    }

    #[test]
    fn each_session_has_its_own_ledger_and_events() {
        let main = paths_from(None, "/Users/me", "ring");
        assert_eq!(
            main.ledger,
            PathBuf::from("/Users/me/.config/ring/ledger.json")
        );
        assert_eq!(
            main.events,
            PathBuf::from("/Users/me/.config/ring/events.jsonl")
        );
        let other = paths_from(None, "/Users/me", "scratch");
        assert_eq!(
            other.ledger,
            PathBuf::from("/Users/me/.config/ring/ledger-scratch.json")
        );
        assert_eq!(
            other.events,
            PathBuf::from("/Users/me/.config/ring/events-scratch.jsonl")
        );
    }

    #[test]
    fn paths_fall_back_to_home_and_know_the_default_session() {
        let paths = paths_from(None, "/Users/me", "default");
        assert_eq!(paths.config_dir, PathBuf::from("/Users/me/.config/ring"));
        assert_eq!(
            paths.socket,
            PathBuf::from("/Users/me/.config/ring/herdr.sock")
        );
        let empty = paths_from(Some(""), "/Users/me", "ring");
        assert_eq!(empty.config_dir, PathBuf::from("/Users/me/.config/ring"));
    }
}
