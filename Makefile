# Ring: a frozen fork of herdr. See ring/BASELINE.md.
ZIG_VERSION := 0.16.0
ZIG_NAME    := zig-aarch64-macos-$(ZIG_VERSION)
ZIG_SHA256  := b23d70deaa879b5c2d486ed3316f7eaa53e84acf6fc9cc747de152450d401489
ZIG_HOME    := $(HOME)/.local/share/ring
ZIG         ?= $(ZIG_HOME)/$(ZIG_NAME)/zig
BINDIR      ?= $(HOME)/.local/bin
RING_CONFIG := $(HOME)/.config/ring
# Tests that already fail on the untouched base commit; one name per line, # comments allowed.
KNOWN_FAILURES := $(shell sed -e 's/\#.*//' -e '/^[[:space:]]*$$/d' ring/known-failures.txt 2>/dev/null)
NEXTEST_FILTER := $(if $(KNOWN_FAILURES),-E 'not ($(subst $(eval ) ,|,$(foreach t,$(KNOWN_FAILURES),test(=$(t)))))',)

.PHONY: help zig build lint test install uninstall

help:
	@echo "make zig     install Zig $(ZIG_VERSION) under $(ZIG_HOME) (once)"
	@echo "make build   release build: target/release/herdr and target/release/ring"
	@echo "make lint    cargo fmt --check and clippy with warnings as errors"
	@echo "make test    nextest, skipping tests listed in ring/known-failures.txt"
	@echo "make install    build, then install ring and ring-herdr into $(BINDIR)"
	@echo "make uninstall  remove them (your ~/.config/ring is kept)"

zig:
	@if [ -x "$(ZIG)" ]; then echo "zig present: $(ZIG)"; else \
	  set -e; tmp="$(ZIG_HOME)/download-$$$$"; mkdir -p "$$tmp"; \
	  curl -fsSL -o "$$tmp/zig.tar.xz" "https://ziglang.org/download/$(ZIG_VERSION)/$(ZIG_NAME).tar.xz"; \
	  got=$$(shasum -a 256 "$$tmp/zig.tar.xz" | cut -d' ' -f1); \
	  if [ "$$got" != "$(ZIG_SHA256)" ]; then echo "zig checksum mismatch: $$got"; exit 1; fi; \
	  tar -xJf "$$tmp/zig.tar.xz" -C "$(ZIG_HOME)"; rm -r "$$tmp"; echo "installed $(ZIG)"; fi

build:
	ZIG=$(ZIG) cargo build --locked --release

lint:
	cargo fmt --check
	ZIG=$(ZIG) cargo clippy --all-targets --locked -- -D warnings

test:
	ZIG=$(ZIG) cargo nextest run --locked $(NEXTEST_FILTER) --status-level fail --final-status-level fail --failure-output final --success-output never

# The old binary is moved aside before the copy: overwriting a running binary in place gets the
# new one killed on macOS. Your own config is never overwritten.
install: build
	@mkdir -p $(BINDIR) $(RING_CONFIG)
	@if [ -e $(BINDIR)/ring-herdr ]; then mv -f $(BINDIR)/ring-herdr $(BINDIR)/ring-herdr.old; fi
	@cp target/release/herdr $(BINDIR)/ring-herdr
	@rm -f $(BINDIR)/ring-herdr.old
	@if [ -e $(BINDIR)/ring ]; then mv -f $(BINDIR)/ring $(BINDIR)/ring.old; fi
	@cp target/release/ring $(BINDIR)/ring
	@rm -f $(BINDIR)/ring.old
	@if [ -e $(RING_CONFIG)/config.toml ]; then echo "kept your $(RING_CONFIG)/config.toml"; \
	  else cp ring/config.toml $(RING_CONFIG)/config.toml && echo "wrote $(RING_CONFIG)/config.toml"; fi
	@echo "installed $(BINDIR)/ring and $(BINDIR)/ring-herdr"

# Claude Code runs Ring's hooks in every session, so `ring` stays until they are gone. The
# settings file is only read here, never written.
uninstall:
	@if [ -f "$(HOME)/.claude/settings.json" ] && grep -qF 'ring hook' "$(HOME)/.claude/settings.json"; then \
	  echo "Ring's hooks are still in ~/.claude/settings.json. Run: ring remove-hooks" >&2; exit 1; fi
	@rm -f $(BINDIR)/ring $(BINDIR)/ring-herdr
	@echo "removed ring and ring-herdr; $(RING_CONFIG) is kept"
