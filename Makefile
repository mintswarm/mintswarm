# Developer conveniences and the cargo targets the gates call. The Makefile holds no versions: each
# target reads them from their one pin.

# The cargo targets the gates call, as `make -f Makefile cargo-SUB -- ARGS`. Each runs one cargo
# command with ARGS, the goals after the first, and runs no cargo-sweep: the gate round sweeps once.
# When the first goal is one of them, only that target is defined, with no built-in suffix rules
# and a terminal catch-all that makes every later goal a no-op, so no word of ARGS, `x.o` included,
# runs a recipe of its own.
CARGO_GOALS := cargo-build cargo-clippy cargo-nextest cargo-test cargo-xtask
FIRST_GOAL := $(firstword $(MAKECMDGOALS))
ARGS := $(wordlist 2,$(words $(MAKECMDGOALS)),$(MAKECMDGOALS))

ifneq ($(filter $(FIRST_GOAL),$(CARGO_GOALS)),)

.PHONY: $(FIRST_GOAL)

ifeq ($(FIRST_GOAL),cargo-build)
cargo-build:
	cargo build --locked $(ARGS)
endif
ifeq ($(FIRST_GOAL),cargo-clippy)
cargo-clippy:
	cargo clippy $(ARGS) --all-targets -- -D warnings
endif
ifeq ($(FIRST_GOAL),cargo-nextest)
cargo-nextest:
	cargo nextest run $(ARGS)
endif
ifeq ($(FIRST_GOAL),cargo-test)
cargo-test:
	cargo test $(ARGS)
endif
ifeq ($(FIRST_GOAL),cargo-xtask)
cargo-xtask:
	cargo xtask $(ARGS)
endif

.SUFFIXES:
Makefile: ;
%:: ; @:

else

.PHONY: required-versions build test cargo-sweep-stamp cargo-sweep-run

# The file whose version input default pins cargo-sweep.
SWEEP_PIN := .github/actions/cargo-sweep/action.yml
# Where cargo-sweep stores its stamp, under build/ so that no stamp lands among the sources.
SWEEP_DIR := build/cargo-sweep

# Fails with one line naming cargo-sweep and its pin when cargo-sweep is not installed.
SWEEP_CHECK = command -v cargo-sweep >/dev/null 2>&1 || { \
  v=$$(yq '.inputs.version.default' $(SWEEP_PIN) 2>/dev/null) || v=; \
  echo "cargo-sweep not found; install the version $(SWEEP_PIN) pins: cargo install --locked --version $${v:-<pin>} cargo-sweep" >&2; \
  exit 1; }
# Sets the access time of every file under a .fingerprint/<unit>/ of the target below its mtime, so
# that cargo's next read moves it past the stamp, then records the stamp. A missing target is no error.
SWEEP_STAMP = $(SWEEP_CHECK); \
  t=$${CARGO_TARGET_DIR:-build/target}; \
  { [ -d "$$t" ] && find "$$t" -path '*/.fingerprint/*/*' -type f -exec touch -a -t 197001020000 {} + || true; }; \
  mkdir -p $(SWEEP_DIR); \
  cargo sweep --stamp $(SWEEP_DIR)
# Removes what no cargo command has read since the stamp. xtask is a small member whose metadata
# names the workspace target.
SWEEP_RUN = $(SWEEP_CHECK); cargo sweep --recursive --file $(SWEEP_DIR) xtask
WORKSPACE_BUILD = cargo build --locked --workspace --all-targets

# Prints each required tool's version, read at run time from the file that pins it.
# Fails, naming the file, when a pin cannot be read. Needs yq, which the gates already require.
required-versions:
	@set -eu; \
	command -v yq >/dev/null 2>&1 || { echo 'required-versions: yq not found; it reads the pins' >&2; exit 1; }; \
	pin() { \
	  v=$$(yq -p "$$2" -o yaml "$$3" "$$1" 2>/dev/null) || v=; \
	  case "$$v" in ''|null) echo "required-versions: cannot read the $$4 pin from $$1" >&2; exit 1;; esac; \
	  printf '%s\n' "$$v"; \
	}; \
	gates=.github/workflows/gates.yml; \
	rust=$$(pin rust-toolchain.toml toml '.toolchain.channel' Rust); \
	nextest=$$(pin $$gates yaml '.jobs[].steps[] | select(.name == "cargo-nextest") | .env.VERSION' cargo-nextest); \
	sweep=$$(pin $(SWEEP_PIN) yaml '.inputs.version.default' cargo-sweep); \
	yqv=$$(pin $$gates yaml '.env.YQ_VERSION' yq); \
	buf=$$(pin web/package.json json '.devDependencies."@bufbuild/buf"' buf); \
	black=$$(pin pyproject.toml toml '.tool.black.required-version' black); \
	node=$$(pin web/.node-version yaml '.' Node); \
	pnpm=$$(pin web/package.json json '.packageManager | select(test("^pnpm@")) | sub("^pnpm@"; "") | sub("\+.*$$"; "")' pnpm); \
	printf '%-14s %-10s %s\n' \
	  Rust "$$rust" rust-toolchain.toml \
	  cargo-nextest "$$nextest" $$gates \
	  cargo-sweep "$$sweep" $(SWEEP_PIN) \
	  yq "$$yqv" $$gates \
	  buf "$$buf" web/package.json \
	  black "$$black" pyproject.toml \
	  Node "$$node" web/.node-version \
	  pnpm "$$pnpm" web/package.json

# Resets the target's .fingerprint access times and records a cargo-sweep stamp.
cargo-sweep-stamp:
	@$(SWEEP_STAMP)

# Removes from the target what no cargo command has read since the last stamp.
cargo-sweep-run:
	@$(SWEEP_RUN)

# Builds every workspace target, tests included, and sweeps what the build did not use.
build:
	@$(SWEEP_STAMP)
	$(WORKSPACE_BUILD)
	@$(SWEEP_RUN)

# Builds as build does and runs every test, then sweeps whatever the tests' outcome, keeping their
# exit code.
test:
	@$(SWEEP_STAMP)
	$(WORKSPACE_BUILD)
	@status=0; cargo nextest run --workspace --no-tests=pass || status=$$?; \
	$(SWEEP_RUN) || status=$$?; \
	exit $$status

endif
