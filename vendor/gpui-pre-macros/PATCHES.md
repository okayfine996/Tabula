# Local compatibility patch

This is `gpui-pre-macros` 0.3.15, patched only to replace the nightly-only
`str::trim_prefix` call with stable `str::strip_prefix`. Cargo builds proc-macro
crates for the host when cross-compiling, so the application's target-only
nightly crate attributes cannot enable that API for this dependency.
