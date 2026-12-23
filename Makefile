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

release:
	@cargo release tag --execute
	@git cliff -o CHANGELOG.md
	@git commit -a -n -m "Update CHANGELOG.md" || true
	@git push origin master
	@cargo release push --execute

update-submodule:
	@git submodule update --init --recursive --remote

.PHONY: build build-cranelift check fmt lint test test-docker test-docker-redis test-docker-secure audit ci doc-backend check-agent-sync release update-submodule
