SHELL := /bin/sh

CARGO ?= cargo
PROFILE ?= release
STATIC ?= 0
SPORE_HOME ?= $(HOME)/.spore
SPORE_BIN := $(SPORE_HOME)/bin
LOCAL_BIN ?= $(HOME)/.local/bin
include-ouro ?= 1

ifneq ($(include-ouro),0)
ifneq ($(include-ouro),1)
$(error include-ouro must be 0 or 1)
endif
endif

ifeq ($(PROFILE),release)
CARGO_PROFILE_FLAG := --release
else
CARGO_PROFILE_FLAG :=
endif

ifeq ($(STATIC),1)
TARGET ?= x86_64-unknown-linux-musl
TARGET_FLAG := --target $(TARGET)
TARGET_DIR ?= target/$(TARGET)/$(PROFILE)
BUILD_ENV := CC_x86_64_unknown_linux_musl="$(CURDIR)/scripts/musl-gcc"
else
TARGET :=
TARGET_FLAG :=
TARGET_DIR ?= target/$(PROFILE)
BUILD_ENV :=
endif

.PHONY: all build sync-version install install-static install-ouro-skill uninstall clean coverage-python

all: build

ifeq ($(STATIC),1)
build: check-static-target

check-static-target:
	@rustup target list --installed 2>/dev/null | grep -qx "$(TARGET)" || { \
		echo "missing Rust target $(TARGET); run: rustup target add $(TARGET)" >&2; \
		exit 1; \
	}
endif

sync-version:
	CARGO="$(CARGO)" bash scripts/sync_version.sh

coverage-python:
	uvx --with coverage --with pytest coverage run --source=. -m pytest tests scripts/test_generate_greeting.py benchmarks/pig_spore/tests benchmarks/tests/test_run.py -q
	uvx --with coverage coverage xml -o coverage.xml
	python3 scripts/check_coverage.py --minimum 70

build: sync-version
	$(BUILD_ENV) $(CARGO) build --workspace $(CARGO_PROFILE_FLAG) $(TARGET_FLAG) --locked

install-static:
	$(MAKE) install STATIC=1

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

uninstall:
	rm -f "$(LOCAL_BIN)/spore"
	rm -f "$(SPORE_BIN)/spore-tui" "$(SPORE_BIN)/spore-server"
	-rmdir "$(SPORE_BIN)" 2>/dev/null || true
	@printf 'Removed Spore binaries and command; %s state was left intact.\n' "$(SPORE_HOME)"

clean:
	$(CARGO) clean
