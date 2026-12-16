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

/// Credits for the About panel. TheaterTalk is built on Mumble's protocol
/// and code, so it says so, and that it is not an official Mumble product.
enum Credits {
  static let text = """
    TheaterTalk Server lets phones, tablets and computers on the same network talk to each other.

    It speaks the Mumble voice chat protocol, so Mumble apps can connect too. Mumble is free, \
    open-source software by the Mumble team (www.mumble.info), released under the BSD 3-Clause \
    licence. TheaterTalk uses Mumble's protocol definitions and ports parts of its encryption code.

    TheaterTalk is an independent project and is not affiliated with or endorsed by the Mumble project.

    ☕ Support this project: buy me a coffee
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
