//! The picker for the Search and Find popups: `fzf`, started with commands that call back into
//! this same binary for the rows and the preview.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::search::SearchEnv;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Popup {
    Search,
    Find,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PickError {
    FzfMissing,
    FzfFailed(String),
}

/// The lines under the box: what this popup looks through, then the icons and the keys.
pub(crate) const SEARCH_HEADER: &str = "SEARCH  every Claude chat on this machine, open or closed. Several words: all must match\n● in Ring  ◐ open elsewhere  ○ closed    Enter: jump or resume   Esc: close";
pub(crate) const FIND_HEADER: &str = "FIND  open in Ring now: space, tab, group, folder, screen text. Several words: all must match\nEnter: jump   shift+←/→: move the preview sideways   Esc: close";

/// `path` as one word of a shell line.
pub(crate) fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.to_string_lossy().replace('\'', r"'\''"))
}

/// The fzf program and arguments for a popup. fzf does no matching of its own (`--disabled`):
/// every change of the query asks this binary, at `exe`, for new rows. A row is four
/// tab-separated fields and fzf shows the fourth.
pub fn fzf_command(popup: Popup, exe: &Path, fzf: &Path) -> (PathBuf, Vec<String>) {
    let exe = shell_quote(exe);
    // Search waits for a pause in typing, so a word does not start a disk search per letter.
    // Find only asks herdr, which is quick, so it answers each letter at once.
    let (rows, wait, prompt, header) = match popup {
        Popup::Search => ("rows search", "sleep 0.2; ", "all chats > ", SEARCH_HEADER),
        Popup::Find => ("rows find", "", "open now > ", FIND_HEADER),
    };
    let args = [
        "--disabled",
        "--ansi",
        "--delimiter",
        "\t",
        "--with-nth",
        "4..",
        "--layout",
        "reverse",
        "--no-sort",
        "--prompt",
        prompt,
        "--header",
        header,
        "--bind",
        &format!("start:reload:{exe} {rows}"),
        "--bind",
        &format!("change:reload:{wait}{exe} {rows} {{q}} || true"),
        "--preview",
        &format!("{exe} preview {{1}} {{2}} {{3}} {{q}}"),
        "--bind",
        &format!("shift-right:execute-silent({exe} shift 20)+refresh-preview"),
        "--bind",
        &format!("shift-left:execute-silent({exe} shift -20)+refresh-preview"),
        "--preview-window",
        "down,45%,wrap",
    ];
    (
        fzf.to_path_buf(),
        args.iter().map(|arg| arg.to_string()).collect(),
    )
}

/// The first three fields of the row fzf printed: kind, id, folder.
pub(crate) fn chosen(line: &str) -> Option<(String, String, String)> {
    let mut fields = line.trim_end_matches('\n').split('\t');
    let (kind, id, folder) = (fields.next()?, fields.next()?, fields.next()?);
    Some((kind.to_string(), id.to_string(), folder.to_string()))
}

/// Run fzf and return the chosen row's fields, or `None` when it was closed without a choice.
pub fn pick(popup: Popup, env: &SearchEnv) -> Result<Option<(String, String, String)>, PickError> {
    let (program, args) = fzf_command(popup, &env.exe, &env.fzf);
    // Where shift+arrow keeps how far the preview is moved, for this popup only.
    let shift_file = std::env::temp_dir().join(format!("ring-shift-{}", std::process::id()));
    // No input of its own: the rows come from the `start` reload. fzf draws on the terminal.
    let output = Command::new(program)
        .args(args)
        .env(crate::popups::SHIFT_FILE, &shift_file)
        .stdin(Stdio::null())
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::NotFound => PickError::FzfMissing,
            _ => PickError::FzfFailed(error.to_string()),
        });
    let _ = std::fs::remove_file(&shift_file);
    let output = output?;
    match output.status.code() {
        Some(0) => Ok(chosen(&String::from_utf8_lossy(&output.stdout))),
        // 1: nothing matched. 130: closed with Esc or ctrl+c.
        Some(1 | 130) => Ok(None),
        code => Err(PickError::FzfFailed(format!("fzf stopped with {code:?}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::tests::env;
    use crate::testing::temp_dir;

    fn args(popup: Popup) -> Vec<String> {
        fzf_command(popup, Path::new("/tmp/a b/ring"), Path::new("fzf")).1
    }

    #[test]
    fn the_fzf_command_calls_back_into_this_binary() {
        let (program, args) = fzf_command(
            Popup::Search,
            Path::new("/tmp/a b/ring"),
            Path::new("/opt/fzf"),
        );
        assert_eq!(program, PathBuf::from("/opt/fzf"));
        let calls: Vec<&String> = args
            .iter()
            .filter(|arg| arg.contains("rows") || arg.contains("preview "))
            .collect();
        assert_eq!(calls.len(), 3, "{args:?}");
        for call in calls {
            assert!(call.contains("'/tmp/a b/ring' "), "{call}");
            assert!(
                !call.contains("$HOME") && !call.contains(" ring "),
                "{call}"
            );
        }
        assert!(args.contains(&"start:reload:'/tmp/a b/ring' rows search".to_string()));
        assert!(args.contains(&"'/tmp/a b/ring' preview {1} {2} {3} {q}".to_string()));
        assert!(args.windows(2).any(|pair| pair == ["--delimiter", "\t"]));
        assert!(args.windows(2).any(|pair| pair == ["--with-nth", "4.."]));
        assert!(args.contains(&"--disabled".to_string()) && args.contains(&"--ansi".to_string()));
    }

    #[test]
    fn a_path_with_a_quote_is_still_one_word() {
        assert_eq!(
            shell_quote(Path::new("/tmp/it's/ring")),
            r"'/tmp/it'\''s/ring'"
        );
    }

    #[test]
    fn search_and_find_differ_only_in_rows_wait_prompt_and_header() {
        // Search waits for a pause in typing: each search reads the disk. Find does not wait.
        let waits = |popup| args(popup).iter().any(|arg| arg.contains("sleep"));
        assert!(waits(Popup::Search) && !waits(Popup::Find));
        let as_find: Vec<String> = args(Popup::Search)
            .into_iter()
            .map(|arg| {
                arg.replace("sleep 0.2; ", "")
                    .replace("rows search", "rows find")
                    .replace("all chats > ", "open now > ")
                    .replace(SEARCH_HEADER, FIND_HEADER)
            })
            .collect();
        assert_eq!(as_find, args(Popup::Find));
        // Both can move the preview sideways.
        for (key, by) in [("shift-right", "20"), ("shift-left", "-20")] {
            let bind = format!("{key}:execute-silent('/tmp/a b/ring' shift {by})+refresh-preview");
            assert!(args(Popup::Find).contains(&bind), "{bind}");
        }
        assert_ne!(args(Popup::Search), args(Popup::Find));
    }

    #[test]
    fn a_missing_fzf_is_reported() {
        let env = env(&temp_dir("nofzf"));
        assert_eq!(pick(Popup::Search, &env), Err(PickError::FzfMissing));
    }

    #[test]
    fn the_chosen_row_is_split_into_its_fields() {
        assert_eq!(
            chosen("chat\tc1\t/r/a\topen  2h  a  you: hi\n"),
            Some(("chat".into(), "c1".into(), "/r/a".into()))
        );
        assert_eq!(chosen(""), None);
        assert_eq!(chosen("no tabs here\n"), None);
    }
}
