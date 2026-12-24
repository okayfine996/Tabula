# Verification

Run what the change can break. State what you skipped and why.

## Always

```bash
cargo +nightly fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
make test
```

The tests in `src/engine/tests.rs` run for every engine in the registry: awkward values stay inside their statement, writes are recognized, engines without SQL refuse SQL, and no other file names a single engine.

## Unit tests for a new engine

- URI parsing: each scheme, default port, TLS modes, namespace, and rejection of secrets in stored options
- The stored connection survives a save and load, and a file written before the change still loads
- Snapshots of quoting, literals, paging, import, DDL and explain. A refusal is also a result to assert
- The literal round trip described in [dialect.md](dialect.md)
- Every write and dangerous statement, for read-only and safe mode
- `Debug` output of the driver and its options contains no secret

## Against a real server

Add the engine to `scripts/docker-tests.py` (`IMAGES` and `configuration`) and to `connect_test` in `src/studio/checks.rs`, then run only that engine:

```bash
python3 scripts/docker-tests.py <engine>
python3 scripts/docker-tests.py postgres mysql redis --jobs 3   # several at once
```

Cover at least:

- Connect with a correct and a wrong password, with TLS verification on, and through an SSH tunnel
- Values: NULL, empty string, large integers, long decimals, binary, JSON, time zones, and non-ASCII text
- Cancel a long query, then use the same connection again
- Editor transaction: commit, roll back, fail in the middle, and disconnect while it is open
- Temporary objects from the editor do not appear in the object browser
- A staged edit with an outdated row fails without writing anything

If the engine has no usable container image, such as a cloud service, say that live behavior is untested, and list the steps for the user to check it by hand. Never use the user's saved connections for testing.

## Dependencies

When a driver crate is added, also run:

```bash
make audit
```
