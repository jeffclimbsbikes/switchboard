# Switchboard for macOS

The menu bar app. It shows what the engine is doing, runs first-run setup and registers the engine as a background
item. Its dashboard window lists sessions, shows their conversations and answers them, and it sets up which switchboard
controls which. It talks to the engine over the [control socket](../docs/control-socket.md). Quitting it leaves the
engine running.

macOS 14 or later, Apple silicon. No third-party packages.

```sh
macos/build.sh                 # macos/dist/Switchboard.app, signed ad hoc, for this machine only; needs Rust (rustup)
swift test --package-path macos
cargo build -p switchboard && SWITCHBOARD_BIN="$PWD/target/debug/switchboard" swift test --package-path macos   # also against the real engine
```

A release builds the program with `packaging/engine.sh` and passes `--engine`, `--licences` and `--no-sign`.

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

The app's `Contents/Helpers/switchboard` is the whole engine and the command line. Run by launchd it writes `~/Library/Logs/Switchboard/engine.log`.
