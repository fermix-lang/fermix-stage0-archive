# Fermix Stage-0 Bootstrap Compiler (Archive)

> **English** | **[简体中文](README.zh-CN.md)**

**This repository is a read-only historical archive of Fermix's original Stage-0 Rust bootstrap compiler.**

Fermix has transitioned to a **100% zero-Rust self-hosted Stage-1 compiler** written in Fermix itself and compiled to strict ISO C23. All active language, compiler, standard library, and tooling development takes place in:

- **[fermix-lang/fermix](https://github.com/fermix-lang/fermix)** — Active self-hosted Stage-1 compiler & language specification
- **[fermix-lang/fermix-formal](https://github.com/fermix-lang/fermix-formal)** — Lean 4 formal verification proofs
- **[fermix-lang/fermix-wheels](https://github.com/fermix-lang/fermix-wheels)** — Real-world systems infrastructure wheels
- **[fermix-lang/fermix-os](https://github.com/fermix-lang/fermix-os)** — Microkernel OS written in Fermix

## Archive Provenance

- **Extracted from**: `fermix-lang/fermix` at commit [`ccda06b`](https://github.com/fermix-lang/fermix/commit/ccda06b920b154a30897b9ae74ad0b569271fa57)
- **Contents**: Frozen snapshot of `Cargo.toml`, `Cargo.lock`, `crates/*` (11 Stage-0 Rust workspace crates), `LICENSE`, and `LICENSE-MULAN`.
- **Status**: Frozen historical reference — no issues, pull requests, or security updates are accepted here.

## License

Dual-licensed under Apache-2.0 (`LICENSE`) and MulanPSL-2.0 (`LICENSE-MULAN`), matching `fermix-lang/fermix`.
