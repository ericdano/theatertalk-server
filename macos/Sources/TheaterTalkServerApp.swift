import SwiftUI

@main
struct TheaterTalkServerApp: App {
  @StateObject private var model = ServerModel()
  @StateObject private var updates = Updates()
  @StateObject private var appearance = Appearance()
  @NSApplicationDelegateAdaptor private var delegate: AppDelegate

  var body: some Scene {
    Window("TheaterTalk Server", id: "main") {
      ContentView()
        .environmentObject(model)
        .environmentObject(appearance)
        .appearance(appearance)
        .onAppear {
          delegate.model = model
          updates.model = model
        }
    }
    .defaultSize(width: 520, height: 560)
    .commands {
      CommandGroup(replacing: .appInfo) {
        Button("About TheaterTalk Server") { Credits.showAboutPanel() }
        CheckForUpdatesButton(updates: updates)
      }
      CommandGroup(after: .help) {
        Button("Buy Me a Coffee…") { NSWorkspace.shared.open(Credits.coffeeURL) }
      }
    }

    // Settings… (⌘,) in the app menu, as in other Mac apps. The toolbar's
    // gear button opens the same window.
    Settings {
      SettingsWindow(updates: updates, appearance: appearance)
        .environmentObject(model)
    }

    MenuBarExtra {
      MenuBarContent(updates: updates).environmentObject(model)
    } label: {
      Image(systemName: model.isRunning ? "waveform.circle.fill" : "waveform.circle")
    }
  }
}

struct MenuBarContent: View {
  @EnvironmentObject var model: ServerModel
  @ObservedObject var updates: Updates
  @Environment(\.openWindow) private var openWindow

  var body: some View {
    if model.isRunning {
      Text("Running · \(model.status.users.count) connected")
      let talking = model.status.users.filter(\.talking).map(\.name)
      if !talking.isEmpty {
        Text("Talking: \(talking.joined(separator: ", "))")
      }
      Button("Stop server") { model.stop() }
    } else {
      Text("Stopped")
      Button("Start server") { model.start() }
    }
    Divider()
    Button("About TheaterTalk Server") { Credits.showAboutPanel() }
    SettingsLink { Text("Settings…") }
    CheckForUpdatesButton(updates: updates)
    Button("Buy me a coffee…") { NSWorkspace.shared.open(Credits.coffeeURL) }
    Button("Open window") {
      openWindow(id: "main")
      NSApp.activate()
    }
    Button("Quit") { NSApp.terminate(nil) }.keyboardShortcut("q")
  }
}

/// Keeps the server running when the window closes (it lives in the menu
/// bar), and stops it cleanly on quit.
final class AppDelegate: NSObject, NSApplicationDelegate {
  weak var model: ServerModel?

  func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { false }

  func applicationWillTerminate(_ notification: Notification) {
    MainActor.assumeIsolated { model?.stop() }
  }
}

/// Credits for the About panel. TheaterTalk's voice chat is based on Mumble's
/// protocol and code, so it says so, carries Mumble's licence, and says that
/// it is not an official Mumble product.
enum Credits {
  static let text = """
    TheaterTalk Server lets phones, tablets and computers on the same network talk to each other.

    Its voice chat is based on Mumble (www.mumble.info), the free, open-source voice chat \
    software by The Mumble Developers. TheaterTalk uses Mumble's protocol, so Mumble apps can \
    connect too, and code ported from Mumble, such as its voice encryption, under Mumble's \
    BSD 3-Clause licence (below).

    TheaterTalk is an independent project and is not affiliated with or endorsed by the Mumble project.

    ☕ Support this project: buy me a coffee

    ——— Mumble's licence ———

    """ + mumbleLicense

  /// Mumble's licence (`proto/LICENSE.mumble`), which its BSD terms ask to
  /// ship with the app.
  static let mumbleLicense = """
    Copyright (C) The Mumble Developers

    All rights reserved.

    Redistribution and use in source and binary forms, with or without modification, are \
    permitted provided that the following conditions are met:

    - Redistributions of source code must retain the above copyright notice, this list of \
    conditions and the following disclaimer.
    - Redistributions in binary form must reproduce the above copyright notice, this list of \
    conditions and the following disclaimer in the documentation and/or other materials \
    provided with the distribution.
    - Neither the name of The Mumble Developers nor the names of its contributors may be used \
    to endorse or promote products derived from this software without specific prior written \
    permission.

    THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY EXPRESS \
    OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF \
    MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE \
    FOUNDATION OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, \
    EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF \
    SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION) \
    HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR \
    TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS \
    SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.

    For questions and inquiries about Mumble's license, please contact license@mumble.info.
    """

  static let coffeeURL = URL(string: "https://buymeacoffee.com/ericdannewitz")!

  @MainActor static func showAboutPanel() {
    let body = NSMutableAttributedString(
      string: text,
      attributes: [.font: NSFont.systemFont(ofSize: 11), .foregroundColor: NSColor.labelColor])
    if let r = text.range(of: "www.mumble.info") {
      body.addAttribute(.link, value: URL(string: "https://www.mumble.info")!, range: NSRange(r, in: text))
    }
    if let r = text.range(of: "buy me a coffee") {
      body.addAttribute(.link, value: coffeeURL, range: NSRange(r, in: text))
    }
    NSApp.orderFrontStandardAboutPanel(options: [.credits: body])
    NSApp.activate()
  }
}
