# AGENTS.md — SigmaOS-pr

## Build & Test

```sh
cargo build
cargo test
cargo clippy -- -D warnings
cargo fmt --check
```

## Rules

- No unsafe code (`#![forbid(unsafe_code)]`).
- No hardcoded secrets — env vars or secret manager only.
- GPL-3.0-or-later. SigmaOS identity only; no upstream project references.
- Single `main` branch; tests follow AAA pattern.
- Component manifest: `COMPONENT.toml`. Interconnect: `tools-sigmaos.sh`.
- NO DEMO & NO STUB — real working code only.
- Fidelity target: byte-identical observable behaviour vs the reference
  tool where applicable.

## Component notes

- pr(1)-compatible page formatter for printing
- Faithful port of GNU coreutils 9.4 pr.c: full page/column engine
  (stored-column balancing via line_vector/end_vector/buff,
  parallel -m merge, across -COLUMN distribution, form-feed
  FF_FOUND/ON_HOLD state machine, -n numbering with number_width
  tab semantics, -e/-i tab expansion/compression, -c/-v control
  char clumps, header via nstrftime -D formats + file-mtime,
  +FIRST[:LAST]/--pages/--columns, old-style -N column digits
  accumulation, -s/-S/-J/-w/-W separator machinery with the
  persistent l/s print_sep_string quirk). getopt_long
  RETURN_IN_ORDER port (leading '-' optstring: operands returned
  inline as c=1). unsafe confined to src/lib.rs (libc FFI:
  mbrtowc/wcwidth/iswcntrl, locale, stat, stdio); main.rs is
  forbid(unsafe).
- Differential contract: stdout/stderr/exit byte-identical to GNU
  pr 9.4 across the 47-case option matrix + 800-case randomized
  fuzz (files, columns, merge, numbering, FF, tabs, errors,
  stdin, page ranges).

## Repository Skill

- Read `.agents/skills/sigmaos-pr-maintenance/SKILL.md` before changing code, tests, manifests, or documentation.
- Also load `~/.agents/skills/sigmaos-universal-component-maintenance/SKILL.md` (universal rules for all SigmaOS repos).
- Also load `~/.agents/skills/sigmaos-engineering-principles-extended/SKILL.md` (domain-specific rules).
- Also load `.agents/skills/sigmaos-debian-mint-parity/SKILL.md`, `.agents/skills/sigmaos-testing-and-verification/SKILL.md`, and `.agents/skills/sigmaos-docs-wiki-and-security/SKILL.md`.
