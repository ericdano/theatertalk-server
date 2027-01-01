# TheaterTalk Server

<img src="branding/theatertalk-icon.png" alt="" width="128" align="right">

Copyright © 2027 Eric Dannewitz. If you find it useful, you can [buy me a coffee](https://buymeacoffee.com/ericdannewitz).

A voice chat server for the people in one building: a cast and crew, a
classroom, an office. Run it on a Mac or a Windows PC and everyone on the same Wi-Fi network
can talk to each other from their phones, tablets or computers, with
channels for each group (Stage, Backstage, Booth…).

TheaterTalk's voice chat is based on [Mumble](https://www.mumble.info) (see
[Credits](#credits-based-on-mumble)). It speaks the Mumble protocol, so any
Mumble client can connect: Mumble on Windows, macOS and Linux, and the Mumble
apps for phones.

## Download

Get it from [Releases](../../releases):

- **Mac**: `TheaterTalk-Server-<version>.zip`, signed and notarized. It needs
  macOS 14 or later and runs on Apple silicon and Intel Macs.
- **Windows**: `TheaterTalk-Server_<version>_windows-x64-setup.exe`, for
  Windows 10 and 11. The installer is not code-signed yet, so Windows
  SmartScreen may warn you: click **More info**, then **Run anyway**. It
  installs for your user only and needs no administrator password.

Both update themselves when a new version comes out.

1. Open **TheaterTalk Server** and click **Start**. Allow it to find devices
   on your local network when macOS asks. On Windows, allow it through the
   firewall on private networks when Windows asks.
2. On each device, open a Mumble client. The server shows up under the
   local network (or LAN) servers. If it doesn't, connect to the address
   shown in the app, port 64738.
3. The first time a device connects it asks you to trust the server's
   certificate. Check that the fingerprint matches the one in the app's
   settings.

## What it does

- Start and stop from the window or the menu-bar icon (the tray icon on
  Windows). Closing the window keeps the server running there.
- Can start when you sign in, so the server is up whenever the computer is.
- Announces itself over Bonjour (`_mumble._tcp`) so clients find it without
  an address.
- Live view of channels, who is connected and who is talking.
- Move, mute, deafen or disconnect people; add, rename and delete channels.
- Optional password, welcome message and user limit.
- Choose the port, and listen on all networks or only the ones you pick
  (say, the show's Ethernet network but not the Mac's Wi-Fi).
- Keeps voice steady on busy Wi-Fi: a device that loses more than 3% of its
  voice packets over UDP is moved to TCP for a while, which trades a little
  delay for no gaps, then tries UDP again.

There are no accounts, permissions, bans or database: everyone who can
connect may talk, whisper, send messages and listen in. The person at the
computer running it is the admin. It is built for a local network, not the internet.

## Layout

| Path | What |
| --- | --- |
| `crates/mumble-core` | Mumble protocol: control messages, OCB2-AES128 voice encryption, voice packet formats, server pings |
| `crates/mumble-server` | The server, plus a headless `mumble-server` command |
| `crates/mumble-server-ffi` | Swift bindings for the Mac app (UniFFI) |
| `macos/` | The SwiftUI Mac app |
| `windows/` | The Windows app (Tauri: Rust with a plain HTML window) |
| `proto/` | Mumble's protocol definitions |

## Building

Requirements: Rust (via `rustup`); for the Mac app Xcode and XcodeGen
(`brew install xcodegen`); for the Windows app Node.js.

```sh
cargo test --workspace                      # unit and end-to-end tests
cargo run -p mumble-server -- --channel Stage --channel Booth
cargo run -p mumble-server -- --interface en0   # only on en0
RUST_LOG=mumble_server=debug cargo run -p mumble-server   # per-device voice stats

cd macos && xcodegen && open TheaterTalkServer.xcodeproj

cd windows && npm install && npx tauri dev   # the Windows app (also runs on a Mac for testing)
```

The Windows installer is built on GitHub by the **Build Windows app**
workflow (Actions tab, "Run workflow").

See [macos/README.md](macos/README.md) for the app.

## Credits: based on Mumble

The voice chat in TheaterTalk is based on [Mumble](https://www.mumble.info),
the free, open-source voice chat software by The Mumble Developers
([github.com/mumble-voip/mumble](https://github.com/mumble-voip/mumble)).
From Mumble, TheaterTalk uses:

- the protocol definitions in [`proto/`](proto), from the Mumble source tree;
- code ported from Mumble's desktop client: the OCB2-AES128 voice encryption
  (`CryptStateOCB2.cpp`) and its tests (`TestCrypt.cpp`), and the varint
  packet encoding.

Mumble version: TheaterTalk speaks the Mumble 1.5 protocol, and Mumble
clients 1.4 and later can connect. The protocol
definitions and ported code come from Mumble's source, last checked against
the 1.7 development branch in December 2026.

Mumble is under the BSD 3-Clause licence; its notice is in
[`proto/LICENSE.mumble`](proto/LICENSE.mumble). The apps show it, with the
licences of everything else they are built with (the Rust crates, and Sparkle
on the Mac): on the Mac under Help ▸ Open-Source Licences
(`macos/Resources/licenses.txt`), on Windows under **Credits**
(`windows/ui/licenses.txt`).

TheaterTalk is an independent project. It is not affiliated with or endorsed
by the Mumble project.

## Licence

BSD 3-Clause. See [LICENSE](LICENSE).
