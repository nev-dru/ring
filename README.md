# Ring

> **This is an unofficial fork of [herdr](https://github.com/ogulcancelik/herdr)** (based on herdr 0.9.5, Apache-2.0).
> It is not affiliated with or supported by the herdr project. Please do not report Ring problems to herdr.
> herdr's own README follows below, unchanged. Its install commands install upstream herdr, not Ring.

Ring adds a queue on top of herdr for people who run many Claude Code sessions at once. It keeps
track of which sessions are waiting for you, takes you to them one at a time, and shows where each
one stopped.

## What Ring adds

- **A queue of sessions that need you.** `prefix+n` jumps to the next one: quick questions before
  reviews, then the longest wait. Pressing it again goes round every waiting session in turn.
- **A card for each session.** Every Claude Code turn ends with a short card: the task, the result,
  the state, and your next step. The sidebar shows that step, and `prefix+c` shows the full card.
- **Groups.** Put spaces in named groups and fold them away in the sidebar.
- **Search and Find.** `prefix+s` searches every Claude conversation on the machine and resumes or
  jumps to the one you pick. `prefix+f` finds among what is open now.
- **Sweep.** `prefix+d` walks you through the sessions left untouched longest, five a day.
- **Stats.** `ring stats` reports how many sessions you move a day and how long they wait.

`ring help` lists every command.

## Install

Ring builds on macOS with Apple silicon. It has not been built on other systems.

You need Rust (the version in `rust-toolchain.toml`), `cargo-nextest` for the tests, and `fzf` and
`ripgrep` for Search and Find.

    make zig        # once: downloads Zig 0.16.0, checksum-verified
    make install    # builds, then installs `ring` and `ring-herdr` into ~/.local/bin
    ring install-hooks   # shows the change to ~/.claude/settings.json and asks first
    ring            # start Ring, or reattach to it

Ring keeps its settings in `~/.config/ring` and does not read or change `~/.config/herdr`, so it
can sit beside a normal herdr install. `make install` writes `ring/config.toml` there on the first
run and never overwrites yours.

To remove it: `ring remove-hooks`, then `make uninstall`.

## What changed from herdr

- `crates/ring-brain/` is new: the `ring` command, its daemon, the queue, cards, search and sweep.
- `src/` has small changes so the sidebar can show groups, Ring's marks and a notice line.
- `Makefile` and `ring/` are new. `ring/BASELINE.md` records the base commit, the test results and
  how each part behaves.

Ring is frozen on herdr 0.9.5 and does not follow newer herdr releases.

---

# herdr


<p align="center">
  <img src="assets/logo.png" alt="herdr" width="100" />
</p>

<p align="center">
  <a href="https://herdr.dev">herdr.dev</a> · <a href="#install">install</a> · <a href="https://herdr.dev/docs/quick-start/">quick start</a> · <a href="https://herdr.dev/docs/">docs</a>
</p>

<p align="center">
  English · <a href="README.zh-CN.md">简体中文</a>
</p>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-666666?labelColor=333333" alt="Apache 2.0 license" /></a>
  <a href="https://github.com/herdrdev/herdr/releases"><img src="https://img.shields.io/github/downloads/herdrdev/herdr/total?labelColor=333333&color=666666" alt="total GitHub release downloads" /></a>
  <a href="https://github.com/herdrdev/herdr/stargazers"><img src="https://img.shields.io/github/stars/herdrdev/herdr?labelColor=333333&color=666666&logo=github" alt="GitHub stars" /></a>
  <a href="https://github.com/herdrdev/herdr/releases/latest"><img src="https://img.shields.io/github/v/release/herdrdev/herdr?label=release&labelColor=333333&color=666666" alt="latest stable release" /></a>
  <a href="https://formulae.brew.sh/formula/herdr"><img src="https://img.shields.io/homebrew/v/herdr?label=homebrew&labelColor=333333&color=666666" alt="Homebrew version" /></a>
  <a href="https://x.com/herdrdev"><img src="https://img.shields.io/badge/follow-%40herdrdev-000000?logo=x&logoColor=white" alt="follow @herdrdev on X" /></a>
</p>

---

https://github.com/user-attachments/assets/043ec09f-4bdd-41d5-aee0-8fda6b83e267

**the runtime your coding agents live on.**

- **detach without stopping work** — herdr keeps terminals running in a background server when you close the client or lose your SSH connection. after a server or machine restart, herdr restores the saved layout and can resume supported agent sessions; the original processes do not survive. [session state →](https://herdr.dev/docs/session-state/)
- **several machines, one window** — keep local work and saved ssh machines together, with a combined agent list and independent reconnects. [remote machines →](https://herdr.dev/docs/connecting-machines/)
- **never hunt for the stuck one** — every pane is marked working, blocked, or idle. when an agent stops and needs an answer, herdr says so.
- **agent-native** — agents drive herdr through the cli and socket api: they can spawn panes, prompt each other, and wait until another agent is genuinely blocked. [agent skill →](https://herdr.dev/docs/agent-skill/)
- **runs what you already run** — claude code, codex, cursor, opencode, grok and the rest. herdr doesn't wrap or replace them; it owns their terminals. building an agent? [add herdr support →](https://herdr.dev/docs/add-herdr-support/)
- **keyboard and mouse, both first-class** — tmux-style prefix keys *and* click, drag, split. pick per moment, not per tool.
- **plugins** — extend panes and workflows. [browse the marketplace →](https://herdr.dev/plugins/)
- **one rust binary, no electron** — runs in whatever terminal you already use.

---

## install

```bash
curl -fsSL https://herdr.dev/install.sh | sh
```

or `brew install herdr` · `mise use -g herdr` · windows: `powershell -ExecutionPolicy Bypass -c "irm https://herdr.dev/install.ps1 | iex"` · [endpoint-protected Windows](https://herdr.dev/docs/windows-beta/) · [binaries](https://github.com/herdrdev/herdr/releases)

then start it where the work lives:

```bash
herdr
```

run your agents, split panes, walk away. `ctrl+b q` detaches, `herdr` reattaches. [quick start →](https://herdr.dev/docs/quick-start/)

## docs

everything lives at [herdr.dev/docs](https://herdr.dev/docs/): [quick start](https://herdr.dev/docs/quick-start/) · [concepts](https://herdr.dev/docs/concepts/) · [supported agents](https://herdr.dev/docs/agents/) · [keyboard](https://herdr.dev/docs/keyboard/) · [configuration](https://herdr.dev/docs/configuration/) · [session state](https://herdr.dev/docs/session-state/) · [connecting machines](https://herdr.dev/docs/connecting-machines/) · [remote](https://herdr.dev/docs/persistence-remote/) · [integrations](https://herdr.dev/docs/integrations/) · [add herdr support to your agent](https://herdr.dev/docs/add-herdr-support/) · [plugins](https://herdr.dev/docs/plugins/) · [socket api](https://herdr.dev/docs/socket-api/)

## thanks

every past sponsor and backer is listed in [SPONSORS.md](./SPONSORS.md) — thank you 🐑

enterprise / partnership: hey@herdr.dev

## agent instructions

if you are an ai agent helping with this repository, read [`AGENTS.md`](./AGENTS.md) before making changes and read [`CONTRIBUTING.md`](./CONTRIBUTING.md) before opening issues or PRs.

## development

```bash
git clone https://github.com/herdrdev/herdr
cd herdr
cargo build --release

just test        # unit tests
just check       # formatting, tests, and maintenance checks
```

## license

Herdr is licensed under the [Apache License 2.0](LICENSE).
