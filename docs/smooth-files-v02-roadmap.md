# Smooth Files v0.2–v0.5 Roadmap: File-Explorer Parity

Status: **planning only** (Step 4 of Milestone C). No feature code is included in this change.
Baseline: Smooth Files `v0.1.0` (GPL-3.0-only), `1,176,576 B` release binary, `main` at the published
v0.1.0 commit. Planning reference: `gelenmedya/rustyfiles` at commit
`e06a4fde1c45f37cc6fa238d356e009ce962fb2f`, workspace version `1.3.6-beta.1`.

## Scope and explicit exclusions

Smooth Files stays a **file manager**, not a shell replacement. Bring over RustyFiles' file-explorer
capabilities only. Explicitly out of scope:

- Dock, Start, Desktop replacement, taskbar replacement, widgets and the top-bar/panel chrome.
- Ferry AirDrop / nearby-device transfer, HyperTask, RustyEQ, HyperDownload, HyperSnip and other
  add-ons.
- OS Open/Save dialog hijacking, shell namespace hijacking, or changing Windows ProgID,
  `File Explorer` registry keys, or accessibility settings.
- Reusing the Smooth shell's branding, icon or binary, or RustyFiles' branding, icons, fonts,
  themes or repository assets.

## Licence and attribution

RustyFiles is **MIT**: `LICENSE` is Copyright (c) 2026 Özer Güzel (gelenmedya), repository
`https://github.com/gelenmedya/rustyfiles`; the inspected tree is commit
`e06a4fde1c45f37cc6fa238d356e009ce962fb2f` (workspace `1.3.6-beta.1`).

MIT is compatible with distributing a combined work under GPL-3.0-only. The plan is:

1. **No blind copying.** Prefer clean-room implementations of the same user-facing behaviour.
   When an algorithm, model or UI pattern is adapted from RustyFiles source, keep the MIT
   copyright + permission notice, add a file header naming the upstream repository, commit and
   file, and record the adaptation in `THIRD-PARTY-NOTICES.md`.
2. Add a `THIRD-PARTY-NOTICES.md` in the Smooth Files repository containing the complete MIT
   licence text (including `Copyright (c) 2026 Özer Güzel (gelenmedya)`), a list of adapted files
   and the upstream commit hash. Mention the notice in README/NOTICE and ship it with releases.
3. MIT imposes no copyleft on Smooth Files' GPL-3.0-only code; the combined distribution remains
   GPL-3.0-only with the MIT notice preserved. Do not import any RustyFiles asset or dependency
   that is not separately licence-compatible (fonts are OFL-1.1, icons Lucide, third-party crates
   have their own notices; audit before copying anything).
4. Do not copy RustyFiles' icon/theme/font assets or trademark. Do not include `vendor/`, the
   macOS Swift shell, or the `rf-nearby`, `rf-launcher`, `rf-dialog`, `rf-shellguard` subsystems.
5. Before any future adaptation, record a one-line licence/commit provenance in the PR and add
   the new dependency to the licence audit.

## Architecture: small core, optional features

Current workspace is deliberately lean: `files-core` (browser/commands/i18n), `files-platform`
(Win32 filesystem, clipboard, IFileOperation, Util), `smooth-compose` (D2D/DWrite/motion/shapes)
and `smooth-files` (view/window/host/CLI/UIA). Keep that split and add pure domain modules first;
Win32/COM goes only in `files-platform` or a feature-gated platform crate.

Proposed modules/crates (create a crate only when it earns its compile-time cost):

- `files-core::workspace`: tab, pane, session, undo-stack and command-registry models (pure).
- `files-core::views`: view-kind, grouping/sort, tag, shelf and Quick Look state models (pure).
- `files-platform::dnd`: `IDropSource` / `IDropTarget` COM adapters; `shellmenu`: optional
  `IContextMenu` bridge; `index`: read-directory watcher/name index; `archive_fs`: provider.
- `smooth-files::overlays`: command palette, tear-out tab windows, Quick Look pane, Shelf,
  progress dialog, treemap; all painted by the existing palette/glass primitives.
- Optional feature crates only when heavy: `files-preview`, `files-archive`, `files-network`,
  `files-convert`, `files-git`. Heavy dependencies stay behind Cargo features and off the default
  path when the feature is not selected.

Cargo features to introduce (names indicative):

`tabs`, `split-view`, `command-palette`, `drag-drop`, `explorer-context-menu`,
`preview-images`, `preview-media`, `preview-pdf`, `archives`, `git-status`, `network-shares`,
`cloud-rclone`, `convert`, `disk-usage`.

Default release keeps the v0.2 Power Core set; preview/archives/network/convert are opt-in until
binary caps are measured. Gate every release with `cargo bloat`/`size` and a release-size check.
Current v0.1.0 baseline: **1,176,576 B**.

## Milestone v0.2 — Power Core

### Scope

- **Tabs**: drag reorder, tear-out into a new window, pin, rename, saved sessions (per-monitor /
  tab-set recall on launch).
- **Dual-pane split view** with independent navigation, selection and focus ring.
- **Bidirectional Windows drag & drop**: `IDropSource`/`IDropTarget` (OLE) with Explorer,
  desktop, browsers and other apps; `CF_HDROP` and `Preferred DropEffect` round-trip reuse.
- **Undo/Redo stack** (`Ctrl+Z` / `Ctrl+Y`) with operation grouping, labels and conflict handling;
  reuse existing `IFileOperation` worker results.
- **Command Palette** (`Ctrl+Shift+P`): searchable registry of existing `FileCommand` +
  workspace commands, keyboard-only flow, recent commands.
- **Optional full Windows Explorer context menu** (`IContextMenu`) as a secondary submenu, behind
  `explorer-context-menu`; own Fluent menu remains the fast default. No shell-extension COM.

### Dependency and binary budget

- Runtime crates: **none new**. Use existing `windows` 0.62 feature flags
  (`Win32_System_Com`, `Win32_System_Ole`, `Win32_System_Threading`,
  `Win32_UI_Shell_Common`, existing `Win32_UI_Shell`, `Win32_UI_WindowsAndMessaging`).
  Session serialization starts as a small versioned text format (no serde required); adopt the
  workspace's existing TOML/serde only if already present.
- Budget: v0.2 default release **≤ 1.7 MB** (+≤0.5 MB over v0.1.0); `explorer-context-menu`
  feature ≤ +60 KB and off by default until measured. No new proc macros, no async runtime.
- Reuse `files-core::FileCommand` as the single command source; palette/tab/context menus call the
  same dispatch path (no parallel shortcut table). Add explicit tests for key parity.

### RustyFiles attribution plan

If adapting RustyFiles tab/session/undo models, command palette semantics, tear-out handling or
`IContextMenu` patterns, add MIT header + `THIRD-PARTY-NOTICES.md` entry for the exact upstream
file and commit. Drag-and-drop COM glue is primarily a Win32/OLE implementation; reference only
the behavioural patterns, not their GPUI code (Smooth Files does not use GPUI).

### UIA / Glass / i18n impact

- UIA: expose tab strip (`TabList`/`TabItem`, SelectionItem + Invoke, names, selected state),
  pane roots (two named panes with distinct names), command palette (dialog + Edit + List),
  undo/redo state, drop targets, and menu/submenu items. Keep existing UIA tree/names stable for
  current checks (51/51 baseline). Add UIA tests for tab select/reorder announcement, split focus,
  palette query/commit, and context-menu submenu.
- Glass: tab strip and pane chrome use existing skin surfaces; tear-out windows reuse the same
  host-backdrop/opaque fallback and HC-safe painting; floating palette/tear-out overlays must
  clamp inside the work area and remain readable in HC and light modes.
- i18n: every new label through `tr(...)`; add keys to all 39 non-English locale files (key-set
  parity test remains mandatory), write a small per-locale plural/format helper for undo labels
  and tab counts; no user-visible strings in code. Bengali labels must fit the 280 px menu width.

### Acceptance focus

Tabs reorder/tear-out/pin/rename/session restore; split-pane independent focus; Explorer↔Smooth
Files drag both directions with copy/move effect; multi-step delete/rename/copy undo/redo; palette
finds and runs every `FileCommand`; optional context-menu submenu behind feature flag; existing
context-menu/locale/UIA tests stay green.

## Milestone v0.3 — Views, Previews & Organisation

### Scope

- **Views**: Details/grid/list/column/Photos masonry; **thumbnail cache on disk** (content-hash
  key, size budget, LRU, invalidation on mtime/size change); Background enumeration for all views.
- **Grouping & multi-column sort**, `Shift+click` sort columns; persist view/group/sort per folder.
- **Quick Look** (`Space`): preview images, video, audio, PDF, code/text and archives; read-only
  overlay, Escape returns focus.
- **Bulk rename** with preview/apply, conflict checks and undo integration.
- **Colour tags**: named palette, file-side storage strategy (sidecar index, never ADS by
  default), group/filter/sort integration.
- **The Shelf**: temporary collect/drag tray; drag out to other apps, clear on exit (opt-in
  persistence).
- **Git status column** (optional feature): branch/dirty/untracked state from local CLI or a
  feature-gated lib; never block UI.
- **Virtual/device folders**: This PC, drives/USB, Phone Link (best-effort via shell namespace);
  explicit failure states and no hanging network calls.

### Dependency and binary budget

- Default: `image` (image previews, optional `preview-images`); Windows `IShellItemImageFactory`
  and Media Foundation via existing `windows` features for thumbnails/video; `windows`
  `Data_Pdf`/WinRT PDF rendering for PDFs behind `preview-pdf`; pure text/code preview and archive
  listing in own code. `preview-media` may use Windows Media Foundation (no bundled codecs).
- `git-status`: parse `git status --porcelain=v2` on a worker thread by default (no libgit2);
  optional `git2` only if async CLI proves too limited. `rf-*` style heavy media crates are not
  copied.
- Budget: default release **≤ 2.4 MB**; with `preview-images`+`preview-pdf` **≤ 2.9 MB**;
  media preview remains behind feature flag. Add a thumbnail-cache disk cap (default 512 MB,
  user-configurable).

### RustyFiles attribution plan

Use RustyFiles only as a feature/UX reference for view modes, Quick Look pipeline ordering, Shelf
semantics, grouping model and colour-tag UX. If their preview-provider trait or archive-preview
hand-off is adapted, include the MIT notice. Do not copy their Swift/macOS implementation,
GPUI widgets, fonts or icons; build D2D/DWrite views in Smooth Files' own stack.

### UIA / Glass / i18n impact

- UIA: expose grid/list/column/photos item containers with SelectionItem/Invoke, Quick Look
  overlay as a named dialog with Close, bulk-rename dialog with validation errors, tag names,
  Shelf list and Git status cell text; announce view/group/sort changes and keep keyboard focus
  deterministic. Do not expose raw thumbnail-cache paths or crash noise.
- Glass: Quick Look pane and Shelf float as translucent-but-legible cards; image previews stay on
  opaque dark/light backing; HC disables blur; avoid per-thumbnail backdrop layers.
- i18n: view names, sort/group labels, tag names (user-defined tags stay verbatim), Quick Look
  loading/unsupported/error strings, bulk-rename preview text, plural counts. Add all keys to the
  39 locales; format dates/sizes using locale-aware helpers; test bn/ru/de truncation in 1.5×.

### Acceptance focus

1k-file folders stay interactive during view switches; cache hit/miss and stderr-free failure
paths; Space opens/closes Quick Look with focus restoration; bulk rename preview equals applied
result and is undoable; tags survive restart; Shelf drag to Explorer; Git column updates on
refresh without UI stalls; virtual folders fail closed and show a retry action.

## Milestone v0.4 — Speed, Storage & Archives

### Scope

- **Non-blocking fast enumeration** for 100k+ files (streamed batches, cancellation, bounded
  memory, backpressure; no full-folder blocking work on the UI thread).
- **Fast small-file copy engine** with per-item progress dialog (queued/active/done, cancel,
  error aggregation, retry/skip, undo hooks); uses existing `IFileOperation` where it is fastest
  and a bounded worker pool for small files.
- **Local drive Name Index** for instant search (volume-scoped, incremental after changes,
  opt-in index folder; no content index by default).
- **On-demand folder sizes** + **Disk Usage treemap** + **Duplicate File Finder** (size prefilter,
  bounded hashing, junction/reparse-point safety, cancellation).
- **Archives as folders**: ZIP, 7z, tar, tar.zst, RAR (read/browse), ISO browse & edit; path
  breadcrumbs inside archives; extract-to-folder and create/edit support where the backend
  allows; safe path-traversal checks and zip-slip/`..` rejection.

### Dependency and binary budget

- Archive backends are feature-gated (`archives`): candidate MIT/Apache-compatible crates `zip`,
  `tar`, `flate2`, `zstd`, `sevenz-rust2`, `lzma-rust2`, ISO support via a permissively licensed
  crate (licence/security audit required before lockfile addition; do not bundle GPL tooling).
  `rarchive`/RustyFiles' own RAR engine is **not** copied; RAR listing/read support may use a
  compatible permissive backend only after audit.
- Index: Windows `ReadDirectoryChangesW`/USN journal via existing `windows` features; no SQLite
  dependency initially—use a compact append-only index with checksums; `rayon` optional only for
  treemap/hash pools and measured against size.
- Budget: default **≤ 3.2 MB** without archives; `archives` **≤ 3.8 MB**; per-item progress dialog
  contributes ≤ 40 KB. Heavy codecs/backends stay off unless feature selected. All archive
  operations run on worker threads with cancellation tokens.

### RustyFiles attribution plan

Reference RustyFiles' provider abstraction (`archive as folder`), folder-size/treemap and
duplicate-finder UX patterns. If any provider trait, archive path parsing or duplicate algorithm
is adapted, preserve MIT notice and upstream commit. Do not vendor their `rf-archive` crate or
`vendor/` tree; select and audit third-party crates directly. Keep all archive tests and fuzz
cases original.

### UIA / Glass / i18n impact

- UIA: progress dialog exposes per-item name/status/percent/cancel; folder-size nodes expose
  calculated/total/partial states; treemap exposes an accessible list alternative (do not rely on
  pixels alone); duplicate finder exposes groups/items; archive path breadcrumbs include archive
  segment names; error rows expose retry/skip.
- Glass: progress and treemap are opaque data surfaces (no backdrop needed); archive breadcrumb
  chips use existing chrome; HC ensures contrast for progress bars and treemap legend.
- i18n: archive formats, progress verbs, cancel/retry/skip, "size pending/partial/denied",
  duplicate-group labels, safety errors. Byte units/date/time via locale-aware helpers; keep
  archive/internal paths verbatim. Add tests for all new keys across 39 locales.

### Acceptance focus

100k-item enumeration remains under input-latency budget with cancellation; copy 10k small files
with visible per-item progress and accurate totals; index search <100 ms for local drive; folder
size/treemap cancel cleanly; duplicate finder finds known duplicate fixtures without following
junctions; archive traversal blocked on malicious paths; RAR/7z/ISO browsing smoke-tested with
isolated fixtures; all existing tests/UIA/glass probes unchanged.

## Milestone v0.5 — Pro Connectivity & Resilience

### Scope

- **Network shares / FTP / SFTP** in the sidebar and address bar (credentials kept in Windows
  Credential Manager, never in `config.toml`; explicit connect/disconnect and error states).
- **Cloud sidebar**: OneDrive, Google Drive, Dropbox, MEGA as filesystem/cloud roots; optional
  `rclone` backend behind `cloud-rclone` feature (no bundled secrets/OAuth clients).
- **Right-click format Convert**: images, audio/video where a backend exists, documents/tables/
  archives; preview/apply, never silent overwrite; user-selected external tools if no safe
  in-process backend.
- **GPU→CPU render fallback** when GPU is saturated/device-lost: keep D2D/DWrite UI responsive by
  switching paint to WARP/CPU path with an explicit diagnostic event; auto-retry GPU on next idle.

### Dependency and binary budget

- Network: `russh` (pure Rust, Apache-2.0/MIT) or `ssh2` (audit native libs) behind `network`;
  SFTP/FTP client crates feature-gated; `suppaftp` candidate; webdav optional. Cloud: rclone
  process integration only, no rclone binary bundled; OAuth helpers via system browser +
  loopback listener (no secrets in config).
- Convert: reuse `image`; media conversion through user-installed tools/Windows APIs; do not
  bundle FFmpeg by default (optional external backend; licence/size audit). Archive convert uses
  existing v0.4 features.
- GPU fallback: no new crate; existing D2D/D3D device-lost handling + WARP/CPU painter.
- Budget: default **≤ 4.0 MB**; `network` optional adds ≤ 0.9 MB, `cloud-rclone` adds ≤ 60 KB,
  `convert` adds ≤ 0.4 MB without bundled media codecs. Every network/cloud feature opt-in and
  disabled in safe mode.

### RustyFiles attribution plan

Reference connection-manager UX and "convert" capability matrix only. Do not copy Ferry,
HyperDownload or add-on code; do not reuse cloud OAuth client IDs/secrets. Any adapted provider
trait must carry MIT notice. Network code and credentials handling remain original/reviewed.

### UIA / Glass / i18n impact

- UIA: network roots and connect dialogs (avoid echoing passwords; use password field),
  drive/cloud labels, connection status/error actions, convert dialog with preview/target
  format, GPU fallback status only in diagnostics (not noisy for screen readers). Never expose
  credentials to UIA name/value; use secure input pattern.
- Glass: connect/convert dialogs remain opaque cards over the main glass surface; no secret
  text in titles/notifications; HC styling for errors/disabled targets.
- i18n: provider names stay product nouns; all connection/error/convert strings through `tr`;
  locale-aware sizes/dates; credential errors never include secrets. Add key-set parity tests and
  render checks in en/bn at 1.5×.

### Acceptance focus

Connect/disconnect FTP/SFTP/share with timeout/cancel and no UI freezes; credentials never appear
in config/logs/UIA; cloud provider mounts via configured backend and fails closed; convert
preview → confirm → apply/undo with no overwrite without confirmation; forced D3D device-loss
falls back to CPU with stable paint and recovers; all prior verification gates remain green.

## v0.2 Phase 1 kickoff (recommended scope)

**Goal:** build the pure, testable workspace foundation without COM/drag-drop or heavy features.

1. `files-core::workspace` models: `Tab`, `TabSet`, `Pane`, `Workspace`, pinned/renamed state,
   saved-session serialization (versioned text), and `UndoStack` with grouped entries.
2. Command registry: one registry over `FileCommand + WorkspaceCommand`, with canonical
   shortcuts (`Ctrl+T`, `Ctrl+W`, `Ctrl+Tab`, `Ctrl+Shift+P`, `Ctrl+Z`, `Ctrl+Y`,
   `Ctrl+Shift+N`, `F2`, `Space`) and command-palette search/filter pure functions.
3. View integration: tab strip + split pane rendering in `smooth-files` using existing
   `Painter`/`Skin` palettes; close/tab-switch/focus-ring keyboard dispatch through the existing
   `key()` path; tear-out and drag-reorder deferred to Phase 2.
4. UIA contracts + tests: stable names/roles for tabs/panes/palette; render fixtures for
   single/two-pane, tab strip, active command palette at 1.5× en/bn dark/light/hc; locale keys
   for new labels in all 39 locales + parity tests.
5. No new runtime crates; budget gate: Phase 1 release ≤ **1.35 MB** (+≤180 KB over v0.1.0);
   keep `smooth-files` view/menu tests and existing 51/51 UIA, 4/4 Glass, 9/9 clipboard probes
   green.

**Phase 2 (after Phase 1 approval):** OLE `IDropSource`/`IDropTarget`, tab tear-out windows,
full Explorer context-menu bridge behind `explorer-context-menu`, per-folder view/session
persistence and end-to-end Windows drag tests.

**Phase 3:** undo/redo operators for rename/delete/copy/move, conflict UX and regression matrix
across existing IFileOperation/clipboard paths.

## Cross-milestone quality gates

- Format, strict Clippy (`-D warnings`), workspace tests, licence audit, no new unsafe outside
  approved platform files, no `taskkill`/`Stop-Process` in probes (graceful `WM_CLOSE`/`--quit`).
- UIA/Glass/i18n regression runs on the real release binary for each milestone; record JSON
  evidence under ignored `target/` (never commit logs).
- Binary-size budget check per feature set; optional features must not leak into the default
  release.
- No Windows ProgID/File Explorer registry writes or accessibility-setting changes from Smooth
  Files; any future default-file-manager integration requires explicit user approval and a
  separate design review.
