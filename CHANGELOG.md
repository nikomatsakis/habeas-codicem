# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- `habeas status` now summarizes false, stale, and missing evidence counts. Combine
  `--false`, `--stale`, and `--missing` to list matching files with one brief line
  each; `--verbose` and `--all` retain the detailed report without category filters.
- `habeas author --stale` and `--missing` select existing invalid records and absent
  records respectively, and can be combined or used without a subject. Explicit
  `--missing` no longer refreshes stale evidence; the unfiltered default still does.

## [0.2.0](https://github.com/nikomatsakis/habeas-codicem/compare/v0.1.0...v0.2.0) - 2026-10-28

### Other

- Add source selectors and Rust function attestations
- Require citations for Rust functions
- Run Symposium hook smoke test from local checkout
- Use Symposium Cargo override in smoke test
- Exercise skill refresh after real debounce interval
- Verify Symposium installation and skill refresh
- Refresh evidence after example changes on main
- Allow smoke fixture to fetch Cargo metadata
- Test Symposium setup hook through consumer dispatch
- Use Symposium sync and add setup session hook
- Move Habeas skill distribution to Symposium
- Add focused test for documented example
- Add cited example definitions and evidence
- Refresh CLI evidence after clap rebase
- Share status and mdBook requirement table rendering
- Align requirement status table columns
- Add status and info commands for requirements
- Use clap for CLI parsing
- Require clap for habeas CLI
- adopt release-plz
