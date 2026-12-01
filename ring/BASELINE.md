# Ring baseline

Ring is a frozen fork of herdr. It never merges newer herdr releases, and nothing is ever pushed to
herdr's repository (`git remote set-url --push origin DISABLED`).

- Base commit: `e8d7d9705a7a2c89cef4dd42079379f05685af87` (herdr 0.9.5), branch `ring`
- Recorded: 2026-11-27, macOS (aarch64)
- Rust: 1.96.1 (pinned by `rust-toolchain.toml`)
- Zig: 0.16.0 at `~/.local/share/ring/zig-aarch64-macos-0.16.0/zig` (`make zig` installs it, checksum-verified)
- Test runner: cargo-nextest (`cargo install cargo-nextest --locked`)

## Test results on the untouched base

`cargo nextest run --locked --no-fail-fast`: 3942 run, 3942 passed, 0 failed, 15 skipped.

`ring/known-failures.txt` is therefore empty. Any test failure on the `ring` branch is caused by Ring's changes.

herdr's own `just test` also runs Python and bun maintenance checks. Those are not part of Ring's gate.

## Rebuild recipe

    make zig      # once
    make build    # target/release/herdr
    make lint
    make test

## First run on macOS: the Documents permission

`ring-herdr` is a new program as far as macOS is concerned. The first time anything inside a Ring
pane reads `~/Documents` (or Desktop, Downloads, iCloud Drive), macOS asks whether "ring-herdr" may
access that folder, and the read blocks until the dialog is answered. Until it is allowed:

- Python can hang at startup in a Ring pane (for example when the user site-packages has `.pth` files
  pointing into `~/Documents`).
- herdr's Claude hook then times out, Ring never learns the conversation id, and that
  conversation is not resumed after a restart.

Allow it once (System Settings → Privacy & Security → Files and Folders → ring-herdr). A rebuild
changes the binary and macOS may ask again.

Verified on 2026-11-27 with that folder access avoided (`PYTHONNOUSERSITE=1`): a Claude
conversation started in Ring was resumed after `ring stop` and `ring`, and its agent group and
group description came back.

## Plan 2: the brain (2026-11-27)

`crates/ring-brain` builds the `ring` command. `make install` puts it at `~/.local/bin/ring`
beside `ring-herdr`. The shell launcher `ring/ring` and the demo's `poc/brain.py` and
`poc/jump.sh` are retired; `poc/search.sh` is still used until plan 4.

- `ring` starts the session and a detached `ring daemon`. The daemon is the only writer of
  `~/.config/ring/ledger.json` (groups, descriptions, the queue). It holds
  `ring-daemon-<session>.lock`, and exits by itself 30 seconds after the session stops.
- `~/.config/ring/events.jsonl` gets one line per event (`waiting`, `answered`, `skipped`) for
  the statistics in plan 5.
- Keys run `ring next`, `ring last` and `ring skip`.
- Tokens the brain owns: `ring_mark`, `ring_wait`, `ring_step`, `ring_prev`, `ring_skip`. It
  reads and repairs `ring_group` and `ring_group_note`, which the sidebar edits.

Tests must never touch the live session: use a temporary `XDG_CONFIG_HOME` and a session name
other than `ring`. A full backup from the switch-over is at `~/.config/ring.backup-plan2`.

## Plan 3: the contract, the hooks and the card (2026-11-28)

Every Claude session in a Ring tab is told to end each turn with a task card (Task, Result,
State, You) and a `✅` or `⏳` last line. The text is `CONTRACT` in `crates/ring-brain/src/card.rs`.

- Two Claude Code hooks do the work: SessionStart runs `ring hook start` (hands over the
  contract, leaves a marker in `~/.config/ring/contract/<session id>`), Stop runs
  `ring hook stop` (saves the turn's card to `~/.config/ring/cards/<session id>.json`, and sends
  a turn with no card back once).
- The hooks act only in an interactive Claude session inside a Ring tab: `HERDR_ENV=1`, the
  socket is Ring's, not a subagent, not `claude -p`. Anywhere else they return at once, print
  nothing and exit 0. They never write the ledger and never talk to herdr.
- The daemon reads the card files. A card sets the queue lane and the row's `ring_step`:
  `⏳` or `Needs you` is the quick lane; `Done` is review; `Waiting on <someone else>` with a
  `✅` is the "later" lane, which is not in the queue but keeps its text on the row.
  A permission prompt never uses a card. A card older than the current working run is ignored.
- `ctrl+b c` (`ring card`) opens the re-entry card: what Claude said next to what Ring saw in
  the transcript. The key is in `ring/config.toml`; an existing `~/.config/ring/config.toml` is
  not rewritten by `make install`, so add the `prefix+c` block by hand (popup, 64 x 20).
- A turn whose Stop input has no `last_assistant_message` saves nothing and is never sent back.

### Installing and removing the hooks

The hooks are NOT installed by `make install`. The user runs `ring install-hooks`, which shows
the exact change to `~/.claude/settings.json`, asks, backs the file up
(`settings.json.ring-backup-<time>`), and writes. `ring remove-hooks` is the reverse.

Order matters, because the hooks run in every Claude session on the machine:

- Install the binary first, then the hooks.
- Remove the hooks first (`ring remove-hooks`), then the binary. `make uninstall` refuses while
  the settings file still mentions `ring hook`.
- Never put a build from before plan 3 at `~/.local/bin/ring` while the hooks are installed:
  it exits 2 on `ring hook`, which blocks every turn end in every session.

Tests and scratch runs use a temporary `XDG_CONFIG_HOME`, a session name other than `ring`, and
`claude --settings <temp file>`; they never touch `~/.claude/settings.json`.

## Plan 4: Search and Find (2026-11-28)

Two popups, both run by the `ring` binary. They need `fzf` and `ripgrep` (`brew install ripgrep fzf`); a missing one is named in the popup. The demo `poc/search.sh` and `poc/search.py` in `~/dev/ring` are retired and no key runs them.

| Key | Command | Does |
|---|---|---|
| ctrl+b s, F9 | `ring search` | Looks through every Claude transcript under `~/.claude/projects`. Enter jumps to the conversation if it is open in Ring, else resumes it (`claude --resume <id>`) in a new tab in its own folder. |
| ctrl+b f | `ring find` | Looks through what is open in Ring: space, tab and pane names, folders, group names and descriptions, saved cards, then the text on screen. Enter jumps there. |

- **Rows.** `ring rows search|find <term>` prints four tab-separated fields: kind (`chat`, `tab`, or `note` for a message), id, folder, display. fzf shows only the display and calls back into the same binary (`ring rows`, `ring preview`, `ring open`) by its own path.
- **Search rules.** A term is plain text, case-insensitive, two characters or more. One row per conversation (changed 2026-11-28, after first use): the row shows how many of its messages hold the term (`12×`), the title Claude Code gave it, and its best match (what the user typed, else Claude's reply, else tool output; the newest of that kind). Conversations are ranked by that count, then newest first, at most 40. With no term, the 40 most recent are listed with their titles. Each row is in fixed columns: an icon (● green, open in Ring; ◐ yellow, open elsewhere; ○ dim, closed; ? when the check failed), the match count, the age, the title (the first prompt when there is none), and where it is (its Ring space › tab, else its folder). The match itself is not on the row: it is in the preview, which lists the messages that hold the term, newest first, with every place the term appears marked dark on yellow. The line under the box explains the icons. The preview shows the folder, then each message with who said it in colour and a blank line between. Transcripts under `subagents/` are not listed. A compaction summary counts as Claude's text.
- **Live state, one rule** (`live.rs`): open in Ring (label `open`, Enter jumps); else listed by `claude agents --json` (label `open elsewhere`, Enter asks first, default no); else closed (label `chat`). If that check fails the label is `chat?` and Enter asks. The check that counts runs at Enter.
- **At start.** When Ring's server is not running, `ring` reads the conversations in herdr's saved layout (`session.json` beside the socket). If any is live in another terminal it names them and asks before starting; anything but `y` or `yes` prints `not started`. It says nothing when reattaching, or when the check fails.
- **Refusals.** A conversation whose folder is gone is not resumed anywhere else. An id that is not a session id never reaches a shell line.
- **Measured** on 107 transcripts, 653 MB: recent list 0.10 s; `ledger` 0.23 to 0.34 s; `the` 0.16 s; preview of the largest transcript (161 MB) 0.26 s; Find on the live session 0.01 s. The design's target is 0.4 s.
- **Hint.** `ring_hint` is now `^b n next · c card · s search`; the sidebar cut the longer one.
- **Deferred.** The minor review findings are in `~/dev/ring/docs/superpowers/plans/2026-11-28-ring-plan-4-ledger.md`.

## Plan 5: the sweep and stats (2026-11-28)

- **The daily sweep, ctrl+b d (`ring sweep`).** One card at a time for the conversations left untouched longest. Keys: `g` go to it, `m` move to a group (a listed number or a new name), `x` close its pane, `k` keep, `q` or Esc stop. It never opens by itself. Keys typed before a card is drawn are thrown away.
- **Who is offered.** A conversation open in Ring with a transcript, idle or done, not the one the user is in, and either from before Ring (`backlog`) or with no message for 24 hours (`SWEEP_AFTER_SECS`). "Last activity" is the time of the last message in the transcript, not the file's date: resuming a conversation changes the file. A swept conversation rests for 7 days (`SWEEP_REST_DAYS`).
- **Five a day** (`SWEEP_BATCH`). The ledger keeps the day's swept conversation ids (`swept_today`); kept, moved, gone-to and closed ones all count, and answering one does not give its slot back.
- **Tokens.** `ring_sweep` on a pane is its rank in today's batch. `ring_swept` is the mark the popup leaves: on the pane, or, for a closed one, the conversation id on the first space. `ring_notice` on the first space is the text the sidebar's hint row shows before the hint, in yellow, such as `3 to sweep`. That hint-row change is the fork's only change in this plan.
- **Close is careful.** Only an idle or done pane the user is not in is closed, after herdr is read again. A close herdr refuses (it would take a worktree group with it; `confirm_close` is left at its default) is shown and the sweep moves on.
- **Events** in `events.jsonl`: `waiting`, `answered` (also for a message to a conversation that was not waiting), `skipped`, `visited`, `opened` (first sight, and each reopening), `swept`, `closed`. A tab counts as closed after it has been missing for 300 s while Ring shows other tabs; gaps in watching (herdr restarting, the daemon starting) do not count. A closed conversation stops waiting.
- **`ring stats`** prints, beside the baseline (2026-10-28 to 2026-11-24): sessions moved a day (mean, median), the median wait, the share answered within 5 minutes, within 1 hour and after 8 hours, the share of wait minutes from waits over 8 hours, conversations with no message for over 3 days, and how many wait now. Only a message counts as a touch.
- **First live reading, 2026-11-28** (the log is a few days old, 4 conversations, 7 waits; too thin to compare): moved a day 1.0 (baseline 7.1); median wait 7.2 min (2.4); within 5 min 43% (64%); after 8 h 14% (4%); wait minutes from waits over 8 h 92.1% (90.8%); untouched over 3 days 0 of 4 (60 of 113). Read it again after about four weeks of use.
- **Deferred.** The minor review findings are in `~/dev/ring/docs/superpowers/plans/2026-11-28-ring-plan-5-ledger.md`.

## After plan 5: a chat that asks is always in the queue (2026-11-30)

A chat Ring first saw idle was treated as backlog and left to the sweep, even when its last message asked the user a question; keeping it in the sweep then hid it for 7 days. Now an idle chat with no wait recorded enters the queue when the last thing said in its transcript is Claude asking something: a ⏳ last line, a state that needs the user, or, in a message with no state line, a last line ending in `?`. It waits from the time of that message, in the quick lane, unseen. A chat that asks nothing is still left to the sweep. The daemon reads this from the end of the transcript, only when the file changes.

## After plan 5: "next" goes round in a ring (2026-11-30)

With three or more chats waiting, `ring next` went back and forth between the top two, because the order never changed when a chat was looked at and not answered. Now the ledger records when the user last moved into each chat (`visited_at`). Chats not visited since they started waiting still come first (quick lane, then review, then the longest wait). The ones already visited follow, the one visited longest ago first, so repeated presses reach every waiting chat in turn. A chat at a permission prompt counts as looked at once it has been visited.
