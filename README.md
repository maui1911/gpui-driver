# gpui-driver

Agent-driven runtime automation for [GPUI](https://www.gpui.rs/) applications.

A small in-process server crate plus a CLI that lets a coding agent (e.g. Claude Code)
inspect a running GPUI app, click through it, and visually verify the result via
screenshots — **without requiring window focus, and even when the desktop session is
locked**. On gpui 0.3.0, screenshots are verified to stay fresh while the window is fully
occluded or minimized; the locked session was verified on the previous gpui only (see
[docs/spike-a.md](docs/spike-a.md)).

```
┌─────────────────────────────┐         ┌──────────────────┐
│ GPUI app (debug build)      │         │ gpui-driver CLI  │
│                             │  TCP    │ (separate proc)  │
│  gpui-driver lib            │◄───────►│                  │
│  ├─ JSON-RPC server         │ JSON-   │  tree / click /  │
│  ├─ element registry        │ RPC     │  screenshot /    │
│  ├─ synthetic input dispatch│         │  wait-idle ...   │
│  └─ backbuffer screenshot   │         └──────────────────┘
└─────────────────────────────┘
        │ writes on startup
        ▼
  %TEMP%/gpui-driver/<pid>.json   (discovery: app name, pid, port, auth token)
```

## Why in-process?

OS-level input injection (`SendInput`, UIA, enigo) needs focus and an unlocked session.
gpui-driver instead dispatches synthetic input through GPUI's own public event path
(`Window::dispatch_event`) — the same hit-testing and handlers a real user exercises —
and reads screenshots back from the renderer, not from the screen. Your machine stays
usable while an agent tests your app, and CI-style runs survive lock screens.

## Installing the CLI

Grab a prebuilt binary from the
[releases page](https://github.com/maui1911/gpui-driver/releases) (Windows, Linux,
macOS — the CLI has no gpui dependency) and put it on your `PATH` as `gpui-driver`,
or build from source:

```console
$ cargo install --git https://github.com/maui1911/gpui-driver gpui-driver-cli
```

## Integrating your app

The driver targets **gpui 0.3.0 from crates.io**. In the app's `Cargo.toml`:

```toml
[dependencies]
gpui = "0.3.0"
gpui_platform = "0.3.0"
gpui-driver = { git = "https://github.com/maui1911/gpui-driver", branch = "gpui-0.3", optional = true }

[features]
# test-support gives screenshots while occluded or minimized:
driver = ["dep:gpui-driver", "gpui_platform/test-support"]
```

```rust
fn main() {
    gpui_platform::application().run(|cx| {
        #[cfg(feature = "driver")]
        gpui_driver::init(cx); // starts server, writes discovery file

        // ... normal app setup
    });
}
```

Annotate the elements an agent should be able to target (and only those):

```rust
use gpui_driver::DriverExt;

div()
    .id("save")
    .on_click(...)
    .driver_id("save_button")          // stable, addressable id
    .driver_text("Save")               // optional text reported in `tree`
```

### Why `gpui_platform/test-support`

gpui 0.3.0 can render a window offscreen on Windows by itself, but
`Window::render_to_image` only exists with gpui's `test-support` feature. Tying that
feature to `driver` means builds without the driver use stock gpui. It adds extra
dependencies to driver builds; gpui documents it as not changing how an application
behaves.

Two alternatives:

- **Patch gpui:** the crates in [`vendor/`](vendor/) are the published 0.3.0 sources
  with only that gate removed ([the diff](vendor/patches/render-to-image.patch)). This
  avoids `test-support`, but applies to every build of the app, with or without the
  `driver` feature. Add all three lines to the workspace root:

  ```toml
  [patch.crates-io]
  gpui = { git = "https://github.com/maui1911/gpui-driver", branch = "gpui-0.3" }
  gpui_platform_windows = { git = "https://github.com/maui1911/gpui-driver", branch = "gpui-0.3" }
  gpui_renderer_d3d11 = { git = "https://github.com/maui1911/gpui-driver", branch = "gpui-0.3" }
  ```

- **Do neither:** `screenshot` falls back to Win32 `PrintWindow` and reports which path
  produced the image (see [Screenshot methods](#screenshot-methods)). `wait-idle` then
  cannot see pixels either (see [`wait-idle` and animations](#wait-idle-and-animations)).

> **⚠️ Never enable the `driver` feature in release builds.** The server accepts
> JSON-RPC on localhost, authenticated only by a token in the user's temp directory.
> It is a debugging/testing tool.

## Driving an app

```console
$ gpui-driver list
demo-app   pid 6828   port 63553   started 2026-06-10T22:05:54Z   alive

$ gpui-driver tree --interactive-only
(window) [0,0 640x420]
  counter_label <Div> "Count: 0" [24,24 592x32]
  increment_button <Stateful<Div>> "Increment" [24,72 104x42]
  open_dialog_button <Stateful<Div>> "Open dialog" [140,72 120x42]
  name_input <Stateful<Div>> "" [24,130 320x44]

$ gpui-driver click increment_button
clicked increment_button at center of [24,72 104x42]

$ gpui-driver wait-idle && gpui-driver screenshot -o shot.png
idle after 197 ms
wrote shot.png (640x420, scale 1, method renderer)
```

Everything addressable has an id; clicks resolve to the element's current center
inside the lib. **Agents never deal in raw coordinates.** Clicking an element covered
by a modal fails with `element_not_visible` (exit code 2) through GPUI's real hit-test
— deliberately, because that's a real UI fact.

Commands: `list · info · windows · tree · query · click · mouse-down · mouse-up · focus ·
type · key · key-down · key-up · scroll · wait-idle · screenshot`. All accept
`--app <name>` / `--pid <pid>`; `--json` gives raw RPC output (automatic when piped).
Exit codes: `0` ok · `2` element/window not found · `3` timeout · `4` no app found ·
`5` protocol/auth error.

An agent skill teaching the workflow ships in [`skill/SKILL.md`](skill/SKILL.md).

## Holding a key or a mouse button

`click`, `key` and `type` press and release at once. For push-to-talk and the like, the
press can last:

```console
$ gpui-driver key space --hold 800          # down, 800 ms, up
sent space, held 801 ms

$ gpui-driver mouse-down talk_button        # down, and stays down
left button down on talk_button at center of [272,72 115x42], for at most 30000 ms

$ gpui-driver query --id-contains talk      # look at the app meanwhile
$ gpui-driver mouse-up
left button up, held 1240 ms
```

`click --hold` and `key-down` / `key-up` work the same way.

- **Nothing stays down forever.** Every CLI call is its own connection, so the app cannot
  tell a client that is gone from one that will come back. It releases the input itself
  after `--max` ms (default 30000, at most 600000), and logs a warning. A CLI that is
  killed during `--hold` leaves the input down for up to 5 s after the planned end.
- Nothing is pressed outside the app: when the app ends, nothing is left down. A `--hold`
  that was running fails with exit code 5. A window that closes takes its keys and buttons
  along.
- `key-up` and `mouse-up` go to the window where the press was. They fail with exit code 5
  if there is nothing to release, for instance because `--max` has passed.
- The end of a `--hold` only releases its own press. It fails with exit code 5 if another
  client released that one and pressed again. `key-up` and `mouse-up` release any press.
- The app answers one request at a time. While `wait-idle` of another client runs, a release
  waits for it, at most until the time limit of the press.
- What is down cannot be pressed again, so `key space` fails while `space` is down.
- `mouse-up` releases at the point where the button went down, also if the element has
  moved since.
- A right click while the left button is down fires the left click: gpui does not look at
  which button goes up, also with a real mouse.
- gpui does not call `on_blur` in a window that is not active. An app that ends a hold there
  does not do so while it is driven in the background.
- A real keyboard repeats a key that is held; the driver does not. A modifier by itself,
  such as `key-down ctrl`, is refused with `unsupported`.
- These commands need an app that was built with a gpui-driver that has them. With an older
  one they fail with exit code 5 and say so; the other commands keep working in both
  directions.

## Workspace layout

| Crate | Purpose |
|---|---|
| `crates/gpui-driver-protocol` | Shared JSON-RPC types (no gpui dependency) |
| `crates/gpui-driver` | In-app server, element registry, input, screenshots |
| `crates/gpui-driver-cli` | The `gpui-driver` binary (no gpui dependency, fast build) |
| `examples/demo-app` | Instrumented example app / e2e target |
| `examples/spike-a` | Occluded/locked screenshot verification harness |
| `vendor/` | Published gpui crates with `render_to_image` ungated |

gpui comes from crates.io. The host app and gpui-driver must resolve to the *same* gpui
version; a weekly CI canary builds against the `main` branch of
[zed-industries/gpui](https://github.com/zed-industries/gpui) to surface breakage early.
To move to a new release, run `tools/update-vendor.sh <version>`: it downloads the
published crates, checks their checksums, re-applies the patch, and updates the
workspace manifest.

## Screenshot methods

The `screenshot` result carries a `method` field telling you how the image was
captured — agents should treat the two very differently:

| `method` | requires | occluded | minimized | session locked |
|---|---|---|---|---|
| `renderer` | the patch above, or `test-support` | ✅ fresh | ✅ fresh | not re-tested on 0.3.0 (fresh on the previous gpui) |
| `printwindow` | nothing (stock gpui) | ⚠️ best effort | ❌ fails with `unsupported` | ⚠️ may be stale/black |

`renderer` reads pixels straight back from the DirectX renderer without presenting, so
the screen state is irrelevant. `printwindow` asks the window to paint itself into a
memory DC (`PrintWindow` + `PW_RENDERFULLCONTENT`); it is a fine fallback while the
window is visible, but its output is not trustworthy evidence once the window isn't.
The CLI prints a warning on stderr whenever the fallback was used.

gpui 0.3.0 stops drawing frames while a window is minimized. The driver forces a draw
before every capture, `tree` and `click`, so results stay current anyway; code that
calls `render_to_image` directly has to do the same.

## `wait-idle` and animations

`wait-idle` redraws the window every 15 to 50 ms, hashes the pixels, and returns once
the hash has not changed for `--quiet` (default 150 ms). It looks at the whole window
and has no way to ignore a region, so:

- While anything animates continuously, such as a pulsing speaking indicator, it runs
  into `--timeout` (default 5000 ms) and exits with code 3. Minimizing does not help.
  The other commands keep working: `click`, `query` and `screenshot` do not wait.
- Something that changes less often than `--quiet`, such as a 600 ms blink, still
  counts as idle between two changes. "Idle" then only means "quiet just now".
- With gpui's `cx.set_reduce_motion(true)`, animations made with `with_animation`
  render one static frame and `wait-idle` returns normally. An app can set that in its
  test setup.
- On stock gpui (`printwindow`) there are no pixels to hash. It compares the ids,
  bounds and texts of the annotated elements instead, and returns while a purely visual
  animation is still running.

## Protocol

Newline-delimited JSON-RPC 2.0 over localhost TCP, one object per line. Every request
carries the `token` from the discovery file. Errors use structured
`error.data.kind`: `element_not_found | element_not_visible | window_not_found |
timeout | unsupported | auth_failed | internal`. See
[`crates/gpui-driver-protocol`](crates/gpui-driver-protocol/src/lib.rs) for the exact
shapes, and [gpui-driver-DESIGN.md](gpui-driver-DESIGN.md) for the design rationale.

## Platform support

| Platform | tree/click/input | screenshot |
|---|---|---|
| Windows | ✅ | ✅ patched: `renderer` (occluded/minimized) · unpatched: `printwindow` fallback |
| macOS | ✅ (untested) | possible upstream (`test-support` Metal path), untested |
| Linux | ✅ (untested) | ❌ `unsupported` (v0) |

## License

Apache-2.0 (matching the vendored gpui crates, which are also
Apache-2.0).
