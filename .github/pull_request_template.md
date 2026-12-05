## Summary

<!-- What changes and why. Keep the "why"; the diff already shows the "how". -->

Closes #

**Milestone:** M?

## Type

- [ ] feat
- [ ] fix
- [ ] test
- [ ] refactor / perf
- [ ] docs
- [ ] build / ci / chore

## How it was tested

- [ ] Core tests: `ctest --preset native` (in `firmware/test/host`)
- [ ] Target build: `idf.py build` (in `firmware/examples/demo`)
- [ ] Host: `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (in `host/`)
- [ ] Conformance: the changed `make_*_cases.py` regenerated, TSV committed
- [ ] On hardware — board, commit and what was observed:

<!-- Logs, measurements or captures that support the change. -->

## Checklist

- [ ] Commits follow Conventional Commits and each one builds and passes tests
- [ ] C++ formatted with clang-format; Rust with rustfmt; Python (conformance/) with ruff
- [ ] Core stays platform-independent (no `esp_*`, `freertos/*`, `driver/*`, LittleFS includes)
- [ ] No dynamic allocation on the logging path; logging never blocks
- [ ] Line format unchanged — or spec, conformance cases, C++ and Rust updated in this PR
- [ ] RAM / flash / timing impact considered (ARCHITECTURE §8, PRD §7 criterion 3)
- [ ] Docs updated: ROADMAP items, ADR for non-obvious decisions, README if user-facing
- [ ] No secrets committed (Wi-Fi credentials, keys, tokens)
