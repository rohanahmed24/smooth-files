# Third-party notices

Smooth Files is GPL-3.0-only. The following third-party work was consulted as a
design reference for the v0.2 Phase 1 workspace/UI work. No RustyFiles source
code, icons, fonts, themes, or other assets are copied or bundled in Smooth
Files.

## RustyFiles — design reference

- Project: `gelenmedya/rustyfiles` (https://github.com/gelenmedya/rustyfiles)
- Inspected commit: `e06a4fde1c45f37cc6fa238d356e009ce962fb2f`
  (workspace version `1.3.6-beta.1`)
- Reference used for: tabbed dual-pane workspace concepts, command-palette
  interaction patterns, and undo/redo history modelling. Smooth Files
  implements these independently in Rust with its own data model, D2D/DWrite
  rendering, Fluent/glass surfaces, UIA tree, and locale bundles.
- Fast-transfer reference: `crates/rf-win/src/fastcopy.rs` at commit
  `e06a4fde1c45f37cc6fa238d356e009ce962fb2f` informed the design patterns for adaptive worker-count selection,
  large-file-first scheduling, `CopyFile2` progress/cancel callbacks, sibling
  staging files for atomic replacement, and shell fallback for reparse points.
  Smooth Files' `files-platform::fastcopy` implementation is original Rust and
  does not copy RustyFiles code, branding, icons, fonts, themes, or assets.
- Licence: MIT (full text below). MIT is compatible with distribution of the
  combined work under GPL-3.0-only; this notice must be preserved.

```text
MIT License

Copyright (c) 2026 Özer Güzel (gelenmedya)

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
