## Summary

<!-- Briefly describe what this PR changes and why. -->

## Related Issues

<!-- Closes #123 -->

## Verification

- [ ] `make fmt` / `cargo +nightly fmt --all -- --check`
- [ ] `make lint` (`cargo clippy --workspace --all-targets --all-features -- -D warnings`)
- [ ] `make test` (`cargo nextest run --workspace --all-features` or `cargo test --locked --all-targets`)
- [ ] `make check-agent-sync` (if `AGENTS.md`, `CLAUDE.md`, or skills were touched)
- [ ] Added or updated tests covering the change

## Screenshots (if UI changed)

<!-- Attach before/after screenshots if applicable. -->
