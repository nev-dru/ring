//! A fake herdr for tests: a Unix socket that answers one JSON request per connection from a
//! table of canned replies and remembers what it was asked.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

static NEXT: AtomicU64 = AtomicU64::new(0);

/// A fresh, empty folder under the system temp dir, unique to this test.
pub(crate) fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "ring-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub(crate) struct FakeHerdr {
    pub socket: PathBuf,
    replies: Arc<Mutex<BTreeMap<String, Value>>>,
    requests: Arc<Mutex<Vec<Value>>>,
    stop: Arc<AtomicBool>,
}

impl FakeHerdr {
    /// Listen on `socket`. Every method answers `{"type":"ok"}` until `reply` says otherwise.
    pub(crate) fn start(socket: PathBuf) -> Self {
        if let Some(parent) = socket.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).unwrap();
        let fake = FakeHerdr {
            socket,
            replies: Arc::default(),
            requests: Arc::default(),
            stop: Arc::default(),
        };
        let (replies, requests, stop) = (
            fake.replies.clone(),
            fake.requests.clone(),
            fake.stop.clone(),
        );
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = stream else { continue };
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_err() {
                    continue;
                }
                let Ok(request) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let method = request["method"].as_str().unwrap_or("").to_string();
                // A reply set for one pane wins over the reply for the method.
                let pane = request["params"]["pane_id"].as_str().unwrap_or("");
                let table = replies.lock().unwrap();
                let body = table
                    .get(&format!("{method} {pane}"))
                    .or_else(|| table.get(&method))
                    .cloned()
                    .unwrap_or_else(|| json!({"result": {"type": "ok"}}));
                drop(table);
                let mut reply = json!({"id": request["id"]});
                for (key, value) in body.as_object().unwrap() {
                    reply[key] = value.clone();
                }
                requests.lock().unwrap().push(request);
                let _ = writeln!(stream, "{reply}");
            }
        });
        fake
    }

    /// Answer `method` with this body, which holds either `result` or `error`.
    pub(crate) fn reply(&self, method: &str, body: Value) {
        self.replies
            .lock()
            .unwrap()
            .insert(method.to_string(), body);
    }

    /// One agent, as herdr's `agent.list` reports it.
    pub(crate) fn agents(&self, agents: Value) {
        self.reply(
            "agent.list",
            json!({"result": {"type": "agent_list", "agents": agents}}),
        );
    }

    pub(crate) fn spaces(&self, spaces: Value) {
        self.reply(
            "workspace.list",
            json!({"result": {"type": "workspace_list", "workspaces": spaces}}),
        );
    }

    pub(crate) fn tabs(&self, tabs: Value) {
        self.reply(
            "tab.list",
            json!({"result": {"type": "tab_list", "tabs": tabs}}),
        );
    }

    pub(crate) fn panes(&self, panes: Value) {
        self.reply(
            "pane.list",
            json!({"result": {"type": "pane_list", "panes": panes}}),
        );
    }

    /// The text on one pane's screen, as `pane.read` reports it.
    pub(crate) fn screen(&self, pane_id: &str, text: &str) {
        self.reply(
            &format!("pane.read {pane_id}"),
            json!({"result": {"type": "pane_read", "read": {"pane_id": pane_id, "text": text}}}),
        );
    }

    /// Every request received so far, oldest first.
    pub(crate) fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }

    /// The requests received for one method.
    pub(crate) fn requests_for(&self, method: &str) -> Vec<Value> {
        self.requests()
            .into_iter()
            .filter(|request| request["method"] == method)
            .collect()
    }

    /// Stop listening and remove the socket, as a stopped herdr does.
    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = std::os::unix::net::UnixStream::connect(&self.socket);
        let _ = std::fs::remove_file(&self.socket);
    }
}

impl Drop for FakeHerdr {
    fn drop(&mut self) {
        self.stop();
    }
}

/// An executable shell script in `dir`, to stand in for an outside program.
pub(crate) fn script(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}
