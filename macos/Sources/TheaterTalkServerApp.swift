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
        Button("Open-Source Licences") { Credits.showLicences() }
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
    Button("Open-Source Licences") { Credits.showLicences() }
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
/// protocol and code, so it says so, and that it is not an official Mumble
/// product. Open-Source Licences shows Resources/licenses.txt (Mumble, the
/// Rust crates, Sparkle), written by scripts/licenses.py.
enum Credits {
  static let text = """
    TheaterTalk Server lets phones, tablets and computers on the same network talk to each other.

    Its voice chat is based on Mumble (www.mumble.info), the free, open-source voice chat \
    software by The Mumble Developers. TheaterTalk uses Mumble's protocol, so Mumble apps can \
    connect too, and code ported from Mumble, such as its voice encryption, under Mumble's \
    BSD 3-Clause licence.

    TheaterTalk is an independent project and is not affiliated with or endorsed by the Mumble project.

    The licences of Mumble and of everything else it is built with are under Help ▸ Open-Source Licences.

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

  @MainActor private static var licencesWindow: NSWindow?

  /// A window with the licences of everything the app is built with.
  @MainActor static func showLicences() {
    if let w = licencesWindow {
      w.makeKeyAndOrderFront(nil)
      NSApp.activate()
      return
    }
    let text = Bundle.main.url(forResource: "licenses", withExtension: "txt")
      .flatMap { try? String(contentsOf: $0, encoding: .utf8) } ?? "The licence list is missing from this build."
    let scroll = NSTextView.scrollableTextView()
    let view = scroll.documentView as! NSTextView
    view.isEditable = false
    view.font = .monospacedSystemFont(ofSize: 11, weight: .regular)
    view.textContainerInset = NSSize(width: 8, height: 8)
    view.string = text
    let w = NSWindow(
      contentRect: NSRect(x: 0, y: 0, width: 640, height: 560),
      styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered, defer: false)
    w.title = "Open-Source Licences"
    w.contentView = scroll
    w.isReleasedWhenClosed = false
    w.center()
    licencesWindow = w
    w.makeKeyAndOrderFront(nil)
    NSApp.activate()
  }
}
