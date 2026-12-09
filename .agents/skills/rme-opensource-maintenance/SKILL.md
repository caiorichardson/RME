---
name: rme-opensource-maintenance
description: >-
  Maintain RME repository structure, dual-language documentation (English primary + PT-BR README),
  ADRs, changelog, license compatibility, and safe Git release hygiene. Use for docs and repo governance.
---

# RME Open Source Maintenance & Documentation

## Objective

Keep `https://github.com/caiorichardson/RME` cleanly organized, legally license-compatible, transparent about experimental maturity, and welcoming to systems contributors.

## When to Use

- Updating `README.md`, `README.pt-BR.md`, `ROADMAP.md`, `CHANGELOG.md`, `CONTRIBUTING.md`, `SECURITY.md`, `LICENSE`, or `docs/adr/`.
- Preparing commits, reviewing dependency licenses, or verifying release readiness.

## Technical Procedures

1. **Documentation Standards**:
   - Maintain **English** as the primary technical documentation language (`README.md`, `docs/architecture.md`, `docs/adr/*`, `SECURITY.md`, `CONTRIBUTING.md`) and provide a faithful **Brazilian Portuguese** `README.pt-BR.md` (plus PT-BR UI localization).
   - Clearly label experimental status, hardware/OS requirements, limitations, and exact uninstall/recovery steps.
2. **License & Dependency Hygiene**:
   - Audit every new Cargo/npm/system dependency license (MIT / Apache-2.0 / BSD-3-Clause compatible) before adding it to `Cargo.toml`.
   - Maintain `CHANGELOG.md` following Keep a Changelog format with verifiable dates and milestones.
3. **Git & Release Hygiene**:
   - Keep commits atomic and descriptive; never commit large binary backing files (`*.rme`, `*.bin`), `target/`, or temporary benchmark dumps (`.gitignore` enforced).
   - Never publish binaries as "stable" releases before passing automated unit, integration, crash-recovery, and clean-VM install/uninstall checks.

## Validation Criteria

- All repository links, file paths, crate names, and CLI flags in docs match the actual files on disk.
- No GPL/incompatible dependency conflicts with the chosen repository license.

## Restrictions & Errors to Avoid

- Never run `git push`, `git push --force`, or create remote tags/releases without explicit repository-owner approval.
- Never claim experimental prototypes are production-ready or safe for mission-critical workloads.
