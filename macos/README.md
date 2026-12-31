# Switchboard for macOS

The menu bar app. It shows what the engine is doing, runs first-run setup and registers the engine as a background
item. Its dashboard window lists sessions, shows their conversations and answers them, and it sets up which switchboard
controls which. It talks to the engine over the [control socket](../docs/control-socket.md). Quitting it leaves the
engine running.

macOS 14 or later, Apple silicon. No third-party packages.

```sh
npm ci && npm run build        # in the repository root; build.sh also needs Rust (rustup)
macos/build.sh                 # macos/dist/Switchboard.app, signed ad hoc, for this machine only
swift test --package-path macos
SWITCHBOARD_BIN="$PWD/dist/cli.js" swift test --package-path macos   # also against the real engine
```

A packaged build passes `--engine`, `--node`, `--claude` and `--no-sign`; see the top of `build.sh`.

A debug build draws every screen in every state to PNG, without touching the engine or macOS settings:

```sh
swift build --package-path macos
macos/.build/debug/Switchboard --snapshot /tmp/shots
```

It shows nothing on screen. The dashboard's sidebar is drawn without its system material there, which only a window on
screen has.

`--windows` opens every window for real, off screen, and fails when one never stops laying itself out. It puts an item in
the menu bar while it runs. CI runs it.

| Path | What it is |
|---|---|
| `Sources/SwitchboardKit` | contract types, socket client, event stream, and the setup, menu, dashboard and machines models |
| `Sources/Switchboard` | the SwiftUI app; the menu bar mark is in `Glyph.swift` |
| `Sources/switchboard-engine` | the launcher: runs the bundled Node with the engine, and writes `~/Library/Logs/Switchboard/engine.log` under launchd |

The app's `Contents/Helpers` holds that Node and `switchboard-claude` (`crates/claude-driver`), which the engine finds beside it.
