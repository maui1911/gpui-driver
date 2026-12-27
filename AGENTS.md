# AGENTS.md

Guidance for coding agents working **on** this repository. (For driving GPUI apps
**with** this tool, read `skill/SKILL.md` instead.)

## What this is

Three-crate workspace: `gpui-driver-protocol` (serde types, no gpui), `gpui-driver`
(in-app JSON-RPC server, gpui from crates.io), `gpui-driver-cli` (the binary, no gpui).
`gpui-driver-DESIGN.md` is the design source of truth; `docs/spike-a.md` and
`docs/spike-b.md` record why the architecture is what it is.

## Build & test

```console
cargo test -p gpui-driver-protocol -p gpui-driver-cli   # fast, no gpui
cargo test -p gpui-driver                               # compiles gpui (slow first time)
cargo build -p demo-app && ./target/debug/demo-app.exe  # e2e target
./target/debug/gpui-driver.exe list                     # then drive it
```

`default-members` excludes gpui-dependent crates so a bare `cargo check` stays fast.

## Invariants to preserve

- **gpui comes from crates.io, patched through `[patch.crates-io]`.** `vendor/` holds the
  published `gpui`, `gpui_platform_windows` and `gpui_renderer_d3d11` with
  `vendor/patches/render-to-image.patch` applied. The patch only removes the
  `test-support` gates around upstream's own `render_to_image`. Never edit `vendor/` by
  hand; run `tools/update-vendor.sh <version>` (Git Bash on Windows), which downloads the
  releases, verifies checksums, applies the patch and bumps the workspace manifest. If
  the patch no longer applies, follow the header of that script. If upstream ever lifts
  the gates, drop the patch and `vendor/`.
- **The driver must also compile against stock gpui**, where `Window::render_to_image`
  does not exist. `RenderToImageFallback` in `handlers.rs` takes care of that: inherent
  methods win over trait methods, so the real one is used when it is there.
- **Everything UI-touching runs on the GPUI main thread.** Server threads only parse
  and forward; handlers run inside `cx.spawn`/`update_window`. Never call gpui from
  the TCP threads.
- **The agent never needs raw coordinates.** Don't add coordinate-based RPCs.
- **Exit codes are a stable contract** (0/2/3/4/5, see `crates/gpui-driver-cli/src/main.rs`).
- **Synthetic input must go through `Window::dispatch_event` / `dispatch_keystroke`**
  (the real hit-test path), not direct handler invocation.
- Registry collection only happens during handler-forced draws (`begin_collect` →
  `refresh()` + `draw(cx).clear()` → `end_collect`); normal frames must stay cheap.

## Gotchas

- gpui 0.3.0 draws no frames while a window is minimized. Force a draw (as
  `capture_image` and `collect_fresh` do) before reading anything back.
- gpui's Windows backend does not implement `get_title`; `window_title` in `handlers.rs`
  asks the HWND.
- `App::open_window` returns a `Task`, so an RPC that arrives right after `init` can see
  no windows yet (`window_not_found`).
- GPUI caches clean views' paint (`reuse_paint`); `window.refresh()` before a forced
  draw is what guarantees every `DriverNode` re-prepaints.
- `dispatch_keystroke` simulates IME (`with_simulated_ime`), which is what makes
  `type_text` reach `key_char`-reading handlers and input handlers. It only sends the key
  down; `press_and_release` in `handlers.rs` adds the key up.
- Tests that need a window use gpui's `TestAppContext`, see `Bench` in `held.rs`. The
  registry is process-wide, so they take turns.
- `demo-app -- --background` opens the e2e target without taking the focus.
- Discovery files in `%TEMP%/gpui-driver/<pid>.json`; the CLI deletes entries whose
  port no longer accepts connections.
