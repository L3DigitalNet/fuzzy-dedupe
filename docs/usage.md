---
schema_version: '1.1'
id: 'reference-000001-fuzzy-dedupe-usage'
title: 'Fuzzy DeDupe Usage'
description: 'How to build, start and try the fuzzy-dedupe desktop application at milestone MS-1, including its environment variables, files and keyboard shortcuts.'
doc_type: 'reference'
status: 'draft'
created: '2026-07-20'
updated: '2026-12-06'
tags:
  - 'usage'
  - 'desktop'
  - 'ms-1'
aliases: []
related: []
---

# fuzzy-dedupe

## NAME

`fuzzy-dedupe` — a Linux desktop application for finding duplicate and near-duplicate plain-text files and reviewing them for cleanup.

## DESCRIPTION

Fuzzy DeDupe is a graphical application built on egui and eframe. It is licensed GPL-3.0-only. It is not a command-line tool: the binary has no subcommands and no options, and you do everything from its window.

This build is milestone MS-1, "UI on fixtures". **There is no real scanner and no real file operation yet.** A scan replays a built-in fixture scenario, and cleanup is simulated. The application reads no file on disk as scan input, and it does not move or delete any file. The folders you add in the New scan dialog are saved as setup only. Use this build to try the interface, not to deduplicate your own files.

The window has two workspaces, Findings and Compare, and a navigation rail with New scan, the two workspaces and a Menu entry. Supporting tasks, such as New scan, Matching rules and Review cleanup, open as popups above the active workspace. The Menu entry (F10) holds Appearance, Zoom, Keyboard shortcuts, Open log folder, About and Quit. Spec §11 describes the interface in full.

## BUILDING AND RUNNING

You need a Linux desktop session (Wayland or X11) and Rust 1.96.0, which `rust-toolchain.toml` pins; rustup installs it on first use. Run these from the repository root:

```bash
cargo run --release -p fuzzy-dedupe-app
```

To build without starting, run `cargo build --release -p fuzzy-dedupe-app`. The binary is `target/release/fuzzy-dedupe`.

## SYNOPSIS

```bash
fuzzy-dedupe
```

The binary reads no command-line arguments. Two environment variables change what it does; see ENVIRONMENT.

## ENVIRONMENT

- `FUZZY_DEDUPE_SCENARIO` — the fixture scenario the application starts on and that New scan replays. One of `large`, `mixed`, `issues`, `empty`, `unicode`, `stale` or `design`. Unset, the application uses `design`. A value that is not one of these names also selects `design`, and the application prints a notice on standard error and writes a warning to its log.
  - `large` — 100,000 rows with every group expanded.
  - `mixed` — small groups that exercise reference and counterpart choice.
  - `issues` — a complete scan with one discovery problem of each kind.
  - `empty` — a scan that finds no relationship.
  - `unicode` — Japanese, Arabic, emoji and decomposed-accent names, a long path and mixed line endings.
  - `stale` — seeded review decisions, plus scripted changes that make them stale.
  - `design` — the sample data used for design review.
- `FUZZY_DEDUPE_MEASURE` — turns on the measurement mode, which is for maintainers checking the MS-1 performance targets. The value is `<scenario>[,run=<n>][,secs=<n>]`, where the scenario is `t1` to `t4`, `run` defaults to 1 and `secs` defaults to 60. A release build in this mode drives one scripted scenario, prints `scenario,run,metric,value_ms` samples to standard output, then quits. It ignores your `preferences.toml` and writes none. An unparseable value leaves the mode off and says why on standard error. When both variables are set, the measurement scenario wins.
- `RUST_LOG` — the log level. Unset or empty, the application logs at info. A value that cannot be parsed also gives info, with a warning in the log. Directives such as `debug` or `fuzzy_dedupe_engine=trace` are accepted.
- `XDG_CONFIG_HOME`, `XDG_STATE_HOME` — move the configuration and state directories; see FILES.

## EXIT STATUS

| Code | Meaning |
| --- | --- |
| `0` | The window was closed or Quit was chosen. |
| non-zero | Startup failed, for example no absolute home directory was found or the window could not be made. |

## FILES

- `$XDG_CONFIG_HOME/fuzzy-dedupe/preferences.toml` — window size, zoom, theme, column widths, comparison view settings, scan setup and saved matching rules. The application writes it when a preference changes. It never holds scan results, the queue or review decisions. A missing file is the first start. An unreadable or newer-version file gives the defaults and a logged warning, and the application leaves the file alone until a preference changes. A file larger than 1 MiB counts as unreadable. Each write goes to a hidden temporary file in the same directory, `.preferences.toml.<pid>.<n>.tmp`, which is then renamed into place. A later write removes a leftover of that name once it is 10 minutes old.
- `$XDG_STATE_HOME/fuzzy-dedupe/logs/fuzzy-dedupe.YYYY-MM-DD.log` — one log file per UTC day. The application deletes its own logs dated more than 7 days earlier and no other file in this directory. Logs record events and file paths, never document text. Menu, then Open log folder, opens this directory.

When `XDG_CONFIG_HOME` or `XDG_STATE_HOME` is unset, empty, relative or contains `..`, the application uses `$HOME/.config` or `$HOME/.local/state` instead. The application creates the directories on first write.

The application does not follow a symbolic link below its own two directories. `$XDG_CONFIG_HOME`, `$XDG_STATE_HOME` and the `fuzzy-dedupe` directory in each may be symbolic links, so a dotfile manager can place them. The `logs` directory, `preferences.toml` and each log file must not be links, and each file must have no second hard link. Where one is, the application neither reads nor writes it: preferences start from the defaults with a logged warning and are not saved, and logging is turned off with a message on standard error.

## KEYBOARD SHORTCUTS

F1 or Ctrl+? opens the Keyboard shortcuts window, which lists these. No shortcut is a single letter, and none moves a file to Trash.

| Scope | Keys | Action |
| --- | --- | --- |
| Global | Ctrl+N | New scan |
| Global | Ctrl+1 / Ctrl+2 | Findings / Compare |
| Global | Ctrl+, | Matching rules |
| Global | Ctrl+Enter | Open Review cleanup |
| Global | Ctrl+= / Ctrl+- / Ctrl+0 | Zoom in / zoom out / reset zoom |
| Global | F10 | Main menu |
| Global | F1 / Ctrl+? | Keyboard shortcuts |
| Global | Ctrl+Q | Quit |
| Findings | Ctrl+F | Search; Esc clears it |
| Findings | Arrow keys, Page Up/Down, Home/End | Move row focus |
| Findings | Right / Left | Expand / collapse a group |
| Findings | Enter | Compare the row against its counterpart |
| Findings | Space | Queue or unqueue; opens Review unique text when needed |
| Findings | Menu key or Shift+F10 | Row menu |
| Findings | Ctrl+Shift+C | Copy path |
| Compare | Alt+Down / Alt+Up | Next / previous change |
| Compare | Alt+Right / Alt+Left | Next / previous candidate |
| Compare | F6 | Switch pane |
| Compare | Alt+Z / Alt+L | Toggle wrap / toggle linked scroll |
| Compare | Ctrl+A / Ctrl+C | Select the whole file in the pane / copy |
| Compare | Esc | Back to Findings |
| Popups | Tab / Shift+Tab | Move focus |
| Popups | Esc | Cancel |
| Popups | Enter | Default action, never destructive |

While a popup is open, global shortcuts do nothing except F10 closing the main menu.

## EXAMPLES

### Start the application

```bash
cargo run --release -p fuzzy-dedupe-app
```

Press Ctrl+N, then choose Start scan. The scan replays the `design` scenario and fills the Findings workspace.

### Replay a different scenario

```bash
FUZZY_DEDUPE_SCENARIO=issues cargo run --release -p fuzzy-dedupe-app
```

The application starts on the `issues` scenario, and New scan replays it.

### Try the empty and large cases

```bash
FUZZY_DEDUPE_SCENARIO=empty target/release/fuzzy-dedupe
FUZZY_DEDUPE_SCENARIO=large target/release/fuzzy-dedupe
```

Run `cargo build --release -p fuzzy-dedupe-app` first. The first shows a scan that found nothing, and the second a 100,000-row findings table.

### Log more detail

```bash
RUST_LOG=debug target/release/fuzzy-dedupe
```

## NOTES

- Cleanup in this build only simulates moving files to Trash. The Review cleanup popup offers no permanent deletion in any state.
- Preferences are the only state the application persists. A scan, its queue and your review decisions end when you start a new scan or quit.

## SEE ALSO

- `docs/specs/canonical/fuzzy-dedupe.md` — the product and architecture specification; §11 covers the workspaces, popups and keyboard map.
- `docs/STATUS.md` — current project status.
