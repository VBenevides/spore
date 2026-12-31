SHELL := /bin/sh

GO ?= go
TARGET_DIR ?= build/go
SPORE_HOME ?= $(HOME)/.spore
SPORE_BIN := $(SPORE_HOME)/bin
LOCAL_BIN ?= $(HOME)/.local/bin
include-ouro ?= 1

ifneq ($(include-ouro),0)
ifneq ($(include-ouro),1)
$(error include-ouro must be 0 or 1)
endif
endif

# The tags keep only the Bash grammar of the pure Go shell parser.
GO_TAGS := grammar_subset,grammar_subset_bash

.PHONY: all source-inputs build build-go test test-go install install-static install-ouro-skill uninstall clean coverage-python gnome-extension

all: build

# Refresh the production-only source embed list before builds and checks.
source-inputs:
	CGO_ENABLED=0 $(GO) generate ./internal

# Product builds are static. The server is also the sandbox and document worker.
build: source-inputs
	CGO_ENABLED=0 $(GO) build -tags $(GO_TAGS) -trimpath -ldflags '-s -w' -o $(TARGET_DIR)/ ./cmd/spore-tui ./cmd/spore-server

# All commands, with symbols. Tests use them.
build-go: source-inputs
	CGO_ENABLED=0 $(GO) build -tags $(GO_TAGS) -trimpath -o build/go/ ./cmd/...

test: test-go

# The race detector needs cgo. Product builds do not use it.
test-go: source-inputs
	CGO_ENABLED=0 $(GO) vet -tags $(GO_TAGS) ./...
	CGO_ENABLED=1 $(GO) test -tags $(GO_TAGS) -race ./...

coverage-python:
	uvx --with coverage --with pytest coverage run --source=. -m pytest tests scripts/test_generate_greeting.py benchmarks/pig_spore/tests benchmarks/tests/test_run.py -q
	uvx --with coverage coverage xml -o coverage.xml
	python3 scripts/check_coverage.py --minimum 70

# Every build is static. The target stays for old instructions.
install-static: install

install: build
	install -d -m 700 "$(SPORE_HOME)"
	install -d -m 700 "$(SPORE_HOME)/sessions" "$(SPORE_HOME)/agent" "$(SPORE_HOME)/skills" "$(SPORE_HOME)/auth" "$(SPORE_HOME)/requests" "$(SPORE_BIN)"
	install -d -m 755 "$(LOCAL_BIN)"
	install -m 755 "$(TARGET_DIR)/spore-tui" "$(SPORE_BIN)/spore-tui"
	install -m 755 "$(TARGET_DIR)/spore-server" "$(SPORE_BIN)/spore-server"
	# Default skills and references are embedded in the binaries. Preserve local overrides.
	@if [ "$(include-ouro)" = 1 ]; then \
		if command -v ouro >/dev/null 2>&1; then \
			$(MAKE) install-ouro-skill; \
		else \
			printf 'Ouro is unavailable; skipped ouro-quality skill.\n'; \
		fi; \
	fi
	ln -sfn "$(SPORE_BIN)/spore-tui" "$(LOCAL_BIN)/spore"
	@printf '\nInstalled Spore:\n'
	@printf '  binaries: %s\n' "$(SPORE_BIN)"
	@printf '  command:  %s\n' "$(LOCAL_BIN)/spore"
	@printf '  state:    %s\n' "$(SPORE_HOME)"
	@printf '\nEnsure %s is on PATH, then run: spore\n' "$(LOCAL_BIN)"

install-ouro-skill:
	@command -v ouro >/dev/null 2>&1 || { echo "ouro is not on PATH; install Ouro first" >&2; exit 1; }
	install -d -m 700 "$(SPORE_HOME)/skills/ouro-quality"
	@tmp=$$(mktemp); trap 'rm -f "$$tmp"' EXIT; \
		ouro skill > "$$tmp" && test -s "$$tmp" || exit 1; \
		install -m 600 "$$tmp" "$(SPORE_HOME)/skills/ouro-quality/SKILL.md"
	@printf 'Installed Ouro skill at %s/skills/ouro-quality/SKILL.md\n' "$(SPORE_HOME)"

# The GNOME side of computer_use. GNOME loads it at the next login.
GNOME_EXTENSION := spore-desktop@spore
gnome-extension:
	install -D -m 644 -t "$(HOME)/.local/share/gnome-shell/extensions/$(GNOME_EXTENSION)" extensions/gnome-shell/$(GNOME_EXTENSION)/metadata.json extensions/gnome-shell/$(GNOME_EXTENSION)/extension.js
	@printf 'Log out and in, then run: gnome-extensions enable %s\n' "$(GNOME_EXTENSION)"

uninstall:
	rm -f "$(LOCAL_BIN)/spore"
	rm -f "$(SPORE_BIN)/spore-tui" "$(SPORE_BIN)/spore-server"
	-rmdir "$(SPORE_BIN)" 2>/dev/null || true
	@printf 'Removed Spore binaries and command; %s state was left intact.\n' "$(SPORE_HOME)"

clean:
	rm -rf build/go
