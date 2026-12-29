# Smooth Files — Notice and Attribution

Smooth Files is an independent companion application. It is **not affiliated with, endorsed by, or maintained by `fursonek/smooth`**.

## Upstream provenance

Extracted from `https://github.com/fursonek/smooth` at branch `feat/smooth-files-m2`, commit `cd659809d344974218057ca8c130ae4ab1e70fec` (parent `4601e5d573294a8c53da509a13157af5d2b9249e`), itself built on M1 `ce5af061ed1f9d189c8e3ff991cb43aad087331b` (PR #1883). The original work is by Smooth contributors and is licensed GPL-3.0-only.

Imported upstream GPL-3.0-only work (verbatim or extracted): `crates/files-core/src/files/*`, `crates/files-core/src/{date,i18n}.rs`, the 40 present locale data files in `crates/files-core/src/lang/*`, `crates/platform/src/{folder,fileops}.rs`, CF_HDROP/DropEffect clipboard behaviour, `crates/shell/src/files_{view,window,uia}.rs`, and minimal supporting slices of core colour and platform clipboard helpers.

New standalone GPL-3.0-only work: `crates/files-core/src/{lib,config}.rs`, `crates/files-platform/src/{lib,stats}.rs`, `crates/smooth-files/src/{main,host,cli,jobs,state,render,win,ui,context_menu}.rs`, `crates/smooth-files/build.rs`, `crates/smooth-files/res/{smooth-files.ico,make_icon.py}`, the standalone Cargo manifests and README. `crates/files-platform/src/util.rs` is a Files-only subset rewritten from upstream utility helpers (registry-write, process-inspection and shell services removed). Smooth Files modifies imported Files modules for standalone use: new crate names, standalone host/CLI, stripped shell features, and a separate file-manager window lifecycle.

Change notice for modified/extracted GPL files:

- `crates/files-core/src/i18n.rs`: accent-folding helper inlined instead of calling Smooth's search module; unrelated calendar test removed.
- `crates/files-platform/src/folder.rs` and `fileops.rs`: module/path edits and test temp root moved under `target/milestone-a-verification`.
- `crates/files-platform/src/clipboard.rs`: owner-program lookup removed (avoids pulling in Smooth's process-inspection layer).
- `crates/smooth-files/src/files_{view,window,uia}.rs`: host names/imports adjusted for the standalone binary.

Reusable support code was imported from the same upstream tree under its original **MIT OR Apache-2.0** licence: `crates/compose/*` (D2D/DWrite/glass renderer), `crates/motion/*`, and `crates/shapes/*`. Their manifests and `LICENSE-MIT` / `LICENSE-APACHE` texts are retained. No endorsement by the upstream authors is implied.

## Changes

Extraction and standalone adaptation: 2026-12-30. The `smooth-files` repository is a new, separate local repository; it does not modify the upstream `smooth` repository or its PR #1883. The Smooth fork's Phase 4 settings toggle is not part of this application.

## Licence

Smooth Files is distributed under the GNU General Public License, version 3 only (`GPL-3.0-only`). See `LICENSE`. The full corresponding source for every distributed binary is this repository at the matching release tag/commit, built with the commands in `README.md`. No warranty is provided; see the licence for details.

## Assets

Smooth Files uses its own name, executable (`smooth-files.exe`) and original icon (`crates/smooth-files/res/smooth-files.ico`, generated deterministically by `res/make_icon.py`; multi-size 16–256 px). It does not reuse the upstream `smooth.ico` asset. No third-party fonts, images, weather data, or icon packs are bundled. Text shaping uses the operating system's DirectWrite fonts.
