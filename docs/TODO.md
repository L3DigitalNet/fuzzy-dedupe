# Project Tasks

## User tasks

- Preserve user-authored priorities and notes here.

## Agent tasks

- T25: run the performance measurement with the owner's go; see [state.md](handoff/state.md).
- T26: run the desktop passes (KDE and GNOME) per `docs/evidence/ms-1/desktop-pass.md`; see state.md.
  - Check Ctrl+Enter with nothing queued: the Review cleanup button is disabled at 0, but the global chord path has no queue check.
  - Confirm what opens; if it is wrong, append a correction task before T27.
  - At 1024 × 600 and 200%, the Findings table scrolls sideways (ruled acceptable); confirm a keyboard route to that scroll exists.
- T27: evidence and owner sign-off; rerun EV-001, EV-002 and EV-006 or record equivalence (`Cargo.lock` and many sources changed in PR #68).
  - T25's measurement driver now starts its scan with the `StartNewScan` intent, the same path as the New scan popup.
- T28: MS-1 close-out.
- Three tests flake under rexec worker load; rerun before believing a failure.
  - `fixtures_contract::large_builds_well_under_a_second`
  - `no_file_mutation::many_sibling_test_modules_are_linear`
  - `no_file_mutation::module_tree_is_linear` (5 s deadline)
- Owner (optional): make the CI checks required status checks on `main`.
- Benchmark matching approaches before treating the algorithm recommendations as settled.
- Owner decision: spec §11.4 Unique column says "—" for none, but the code draws an empty cell for an unknown count; revise.
  - Proposed: "the cell is empty when the count against the row's counterpart is not known, which never means none."
- Plan text lags code; fix at the next MS-1 plan revision.
  - D-011 lists `cfg(`, `cfg!(` and `cfg_attr(` under rule 5a, but the script also checks `cfg_select!`.
  - D-015 says retention deletes only expired logs; `log_retention.rs` also sweeps the writer's stale temporary files (over 10 minutes old).
- Revisit the four `deny.toml` advisory ignores (RUSTSEC-2026-0192, -0370, -0371, -0372) when upstream fixes them; they have no expiry.
- Upstream: L3DigitalNet/project-standards#279 (job timeouts, caller permissions and SHA pins in the three managed workflows).
- On the rexec worker run `cargo audit` before `cargo deny`: deny's yanked check reads the cached crates.io index, which audit refreshes.
- Hardening left open by decision:
  - No `O_NOFOLLOW` or `O_NONBLOCK` on the app-owned writer's opens (same-user race; needs platform constants without a new dependency).
  - On Windows the writer checks file type only, with no link count or identity check.
  - The file-mutation guard does not scan auto-discovered `build.rs`, `examples/` or `benches/`, nor `UnixListener::bind`.
  - The boundary checker's unit test covers rule 5a only.
- Preferences the owner may revisit: a partial `[matching_rules]` table drops the whole saved rule set; a partial `[window]` drops the window record.
  - Both are documented in the module; a wrong TOML type still makes the file unreadable.
