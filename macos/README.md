# TheaterTalk Server (macOS)

Copyright © 2026 Eric Dannewitz. If you find it useful, you can [buy me a coffee](https://buymeacoffee.com/ericdannewitz).

A Mac app that runs a voice chat server for devices on the same network:
phones and tablets with the TheaterTalk app, the official Mumble apps, or
anything else that speaks the Mumble protocol.

- Start and stop from the window or the menu-bar icon. Closing the window
  keeps the server running in the menu bar.
- Announces itself over Bonjour (`_mumble._tcp`), so TheaterTalk and the
  Mumble desktop client find it without typing an address.
- Live channel tree: who is connected, from which device, and who is
  talking right now.
- Right-click a user to move, mute, deafen or disconnect them; right-click a
  channel to add a sub-channel, rename or delete it. Channels are saved and
  come back on the next start.
- Optional password, welcome message, user limit, and "start when the app
  opens".
- Choose the port, and whether to listen on all networks or only some (for
  example Ethernet but not Wi-Fi). The server then accepts connections and
  announces itself only on those.

There are no accounts, ACLs, bans or database: everyone who can connect may
talk, whisper, send messages and listen to other channels. The person at the
Mac is the admin. It is meant for a theatre, classroom, home or office
network, not the internet.

The server itself is the Rust crate [`crates/mumble-server`](../crates/mumble-server),
which uses the protocol and encryption code in `mumble-core`.
`crates/mumble-server-ffi` exposes it to Swift with UniFFI.

## Building

Requirements: Xcode, Rust (`rustup`), and XcodeGen (`brew install xcodegen`).

```sh
cd macos
xcodegen                     # creates TheaterTalkServer.xcodeproj
open TheaterTalkServer.xcodeproj
```

Xcode runs `scripts/build-macos-server.sh` before each build. It compiles
the Rust library for Apple silicon and Intel and regenerates the Swift
bindings in `macos/Generated/`.

The server certificate is kept in
`~/Library/Application Support/TheaterTalk Server/`. Clients pin it the
first time they connect, so deleting it makes every device ask again.

## Testing without the app

```sh
cargo run -p mumble-server -- --name "Test" --channel Stage --port 64738
cargo test -p mumble-server     # end-to-end tests with the mumble-core client
```

## Credits

TheaterTalk speaks the [Mumble](https://www.mumble.info) voice chat
protocol. Mumble is free, open-source software by the Mumble team, released
under the BSD 3-Clause licence. TheaterTalk uses Mumble's protocol
definitions and ports parts of its encryption code; see
`proto/LICENSE.mumble`. TheaterTalk is an independent project and is not
affiliated with or endorsed by the Mumble project.
