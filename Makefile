build:
	@cargo build --workspace

# Optional nightly with rustc-codegen-cranelift-preview and the project's MSRV.
CRANELIFT_TOOLCHAIN ?= nightly-2026-12-19
build-cranelift:
	@cargo +$(CRANELIFT_TOOLCHAIN) --config .cargo/cranelift.toml build --workspace --locked

check:
	@cargo check --workspace --all-targets --all-features

fmt:
	@cargo +nightly fmt --all

lint:
	@cargo +nightly fmt --all -- --check
	@cargo clippy --workspace --all-targets --all-features -- -D warnings

test:
	@cargo nextest run --workspace --all-features
	@if [ -f src/lib.rs ]; then cargo test --workspace --all-features --doc; fi

# Separate from 'test' because these suites download and start real servers.
# Suites that run at the same time. Each one starts its own servers, and several Oracle
# containers at once can slow the checks down until they time out.
DOCKER_JOBS ?= 1

test-docker:
	@python3 scripts/docker-tests.py --jobs $(DOCKER_JOBS) --pairs --topologies --pg-debugger --secure --mail --accounts --kerberos $(if $(PSQLODBC_DRIVER),--odbc-postgres-driver "$$PSQLODBC_DRIVER")

test-agents:
	@python3 scripts/agent-tests.py

check-ai-questions:
	@python3 scripts/ai-questions.py check

test-docker-redis:
	@python3 scripts/docker-tests.py redis redis-json --topologies

test-docker-secure:
	@python3 scripts/docker-tests.py --secure

audit:
	@cargo audit
	@cargo deny check

ci: lint test audit

doc-backend:
	@if command -v clade >/dev/null 2>&1 && clade auth status --json 2>/dev/null | grep -q '"origin"'; then \
		echo clade; \
	elif command -v clade >/dev/null 2>&1; then \
		echo "clade is installed but not logged in: run 'clade login' (or 'clade doctor')" >&2; \
		exit 1; \
	else \
		echo local; \
	fi

check-agent-sync:
	@cmp -s CLAUDE.md AGENTS.md || { \
		echo "AGENTS.md must stay in sync with CLAUDE.md"; \
		echo "Update both files with the same shared project instructions."; \
		exit 1; \
	}
	@tmp_dir=$$(mktemp -d); \
	trap 'rm -rf "$$tmp_dir"' EXIT; \
	cp -R .claude/skills "$$tmp_dir/expected-skills"; \
	find "$$tmp_dir/expected-skills" -name SKILL.md -exec perl -0pi -e 's/CLAUDE\.md/AGENTS.md/g; s/Claude/Codex/g; s/claude/codex/g' {} +; \
	diff -ru --exclude agents "$$tmp_dir/expected-skills" .agents/skills || { \
		echo "Codex skills must stay in sync with Claude skills after Claude-to-Codex renaming."; \
		echo "Update .claude/skills first, then mirror the shared content into .agents/skills."; \
		exit 1; \
	}

# Lists the licenses of the crates in the program, for the packages.
licenses:
	@python3 -I scripts/third-party-licenses.py target/licenses/THIRD-PARTY-LICENSES.txt

# The version must be the same in both manifests and, when TAG is given, in the tag.
check-version:
	@cargo_version=$$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1); \
	package_version=$$(sed -n 's/^version = "\(.*\)"/\1/p' Packager.toml | head -1); \
	if [ "$$cargo_version" != "$$package_version" ]; then \
		echo "Cargo.toml has $$cargo_version, Packager.toml has $$package_version" >&2; exit 1; \
	fi; \
	if [ -n "$(TAG)" ] && [ "$(TAG)" != "v$$cargo_version" ]; then \
		echo "The tag $(TAG) does not match version $$cargo_version" >&2; exit 1; \
	fi; \
	echo "version $$cargo_version"

check-workflows:
	@actionlint .github/workflows/*.yml

# Builds the packages of this platform. FORMATS and OUT_DIR are optional.
package: check-version
	@$(if $(filter Darwin,$(shell uname -s)),MACOSX_DEPLOYMENT_TARGET=11.0 )TABULA_COMMIT=$$(git rev-parse HEAD) cargo build --locked --release
	@$(MAKE) licenses
	@CI=true cargo packager --release --config Packager.toml \
		$(if $(FORMATS),--formats $(FORMATS)) $(if $(OUT_DIR),--out-dir $(OUT_DIR))

# Drafts the changelog entry of the version from the commits since the last tag, for editing.
changelog: check-version
	@git cliff --unreleased --tag v$$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1) \
		--prepend CHANGELOG.md

# Serves the website at http://localhost:8017.
site:
	@python3 -m http.server 8017 --bind 127.0.0.1 --directory site

# Tags the reviewed commit and pushes the tag, which starts the release workflow.
release: check-version
	@cargo release tag --execute
	@cargo release push --execute

# Resolves ASLR-independent offsets in a Format 2 crash report using separated release symbols.
symbolicate:
	@python3 -I scripts/symbolicate.py --report "$(REPORT)" $(if $(SYMBOLS),--symbols "$(SYMBOLS)") $(if $(EXE),--exe "$(EXE)")

update-submodule:
	@git submodule update --init --recursive --remote

.PHONY: build build-cranelift check fmt lint test test-agents check-ai-questions test-docker test-docker-redis test-docker-secure audit ci doc-backend check-agent-sync check-workflows licenses check-version package changelog site release symbolicate update-submodule
