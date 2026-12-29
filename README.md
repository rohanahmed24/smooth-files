# Smooth Files

**Smooth Files** is an independent, lightweight native Windows 11 file explorer built to work as a companion for [Smooth](https://github.com/fursonek/smooth). Choose `smooth-files.exe` under *Smooth → Settings → General → Programs → File manager*; Smooth can then open it from Win+E and "Show in folder".

Smooth Files is **not affiliated with, endorsed by, or maintained by `fursonek/smooth`**. It is a separate program with its own repository, executable name, and release cycle. It does not replace Explorer, install a Win+E hook, edit the registry, or modify Smooth's configuration.

## Current milestone (v0.1, Milestone A)

- Smooth Files M1 browsing, selection, keyboard/command model, breadcrumb, sidebar, UIA tree, D2D/DWrite text (including Bengali shaping), glass backdrop, dark/light/high-contrast palettes.
- M2 Phase 1 selection/commands/UIA events.
- M2 Phase 2 dedicated STA `IFileOperation` worker, `CF_HDROP` + `Preferred DropEffect` clipboard interop, `F2` rename, `Ctrl+Shift+N` new folder, permanent-delete confirmation.
- CLI: no arguments opens Home; one quoted folder argument opens that folder; `file:///` and UNC paths are supported. `--render` produces deterministic regression PNGs.

```text
smooth-files.exe
smooth-files.exe "D:\Projects\My Folder"
smooth-files.exe "\\server\share\বাংলা"
smooth-files.exe --render out.png --theme dark --lang bn --scale 1.5
```

Milestone A passes compile, unit-test, formatting and lint gates. Runtime UIA, live glass, clipboard round-trip, per-item operation progress and recycle-only fallback are verified in Milestone B. The Milestone A executable does not embed a custom icon resource (Windows shows the default executable icon); it does not reuse the upstream `smooth.ico`.

Milestone B (Fluent context menu and runtime UIA/Glass/render/clipboard verification) is not included yet.

## Build

```text
cargo test --workspace --locked
cargo build --release --locked -p smooth-files --bin smooth-files
```

Requires Windows 11 x64 and Rust 1.90+ (verified with rustc 1.100.1). Release executable: `target/release/smooth-files.exe`.

## Licence and attribution

GPL-3.0-only. Smooth Files is extracted from the `smooth` project by `fursonek` and contributors; see [NOTICE.md](NOTICE.md) for commit provenance, modified files, and third-party notices. The reusable renderer support crates (`crates/compose`, `crates/motion`, `crates/shapes`) retain their original `MIT OR Apache-2.0` licence and copyright texts.
