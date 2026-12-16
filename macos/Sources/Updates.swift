import Combine
import Sparkle
import SwiftUI

/// Auto-update through Sparkle. The app checks the appcast on the latest
/// GitHub release every hour, and an update is only installed when someone
/// clicks Install (or, if they ticked "automatically install", when the app
/// quits). Installing restarts the server, so background checks are skipped
/// while any device is connected: the prompt never appears mid-show.
@MainActor
final class Updates: NSObject, ObservableObject, SPUUpdaterDelegate {
  @Published private(set) var canCheck = false
  weak var model: ServerModel?
  private var controller: SPUStandardUpdaterController!

  override init() {
    super.init()
    controller = SPUStandardUpdaterController(
      startingUpdater: true, updaterDelegate: self, userDriverDelegate: nil)
    controller.updater.publisher(for: \.canCheckForUpdates).assign(to: &$canCheck)
  }

  func checkForUpdates() {
    controller.checkForUpdates(nil)
    NSApp.activate()
  }

  /// Check the feed every hour (while nobody is connected).
  var automaticallyChecks: Bool {
    get { controller.updater.automaticallyChecksForUpdates }
    set {
      objectWillChange.send()
      controller.updater.automaticallyChecksForUpdates = newValue
    }
  }

  /// Download in the background and install when the app quits.
  var automaticallyInstalls: Bool {
    get { controller.updater.automaticallyDownloadsUpdates }
    set {
      objectWillChange.send()
      controller.updater.automaticallyDownloadsUpdates = newValue
    }
  }

  var lastChecked: Date? { controller.updater.lastUpdateCheckDate }

  nonisolated func updater(_ updater: SPUUpdater, mayPerform updateCheck: SPUUpdateCheck) throws {
    guard updateCheck == .updatesInBackground else { return }
    let busy = MainActor.assumeIsolated { !(model?.status.users.isEmpty ?? true) }
    if busy {
      throw NSError(
        domain: "org.theatertalk.server", code: 1,
        userInfo: [NSLocalizedDescriptionKey: "Devices are connected; checking for updates later."])
    }
  }
}

struct CheckForUpdatesButton: View {
  @ObservedObject var updates: Updates

  var body: some View {
    Button("Check for Updates…") { updates.checkForUpdates() }
      .disabled(!updates.canCheck)
  }
}

struct UpdatesSettings: View {
  @ObservedObject var updates: Updates

  private var version: String {
    let info = Bundle.main.infoDictionary ?? [:]
    let short = info["CFBundleShortVersionString"] as? String ?? "?"
    let build = info["CFBundleVersion"] as? String ?? "?"
    return "\(short) (\(build))"
  }

  var body: some View {
    Form {
      Section {
        LabeledContent("Installed version", value: version)
        LabeledContent("Last checked") {
          if let d = updates.lastChecked {
            Text(d, format: .dateTime.month().day().hour().minute())
          } else {
            Text("Never")
          }
        }
        HStack {
          Spacer()
          Button("Check for Updates Now") { updates.checkForUpdates() }
            .disabled(!updates.canCheck)
        }
      }
      Section {
        Toggle("Check for updates automatically", isOn: $updates.automaticallyChecks)
        Toggle("Download and install updates when I quit", isOn: $updates.automaticallyInstalls)
          .disabled(!updates.automaticallyChecks)
      } footer: {
        Text(
          "Automatic checks happen every hour, but never while devices are connected. "
            + "Installing an update restarts the server and disconnects everyone, so it only "
            + "happens when you click Install, or when you quit the app if you choose that above."
        )
        .font(.caption).foregroundStyle(.secondary)
      }
    }
    .formStyle(.grouped)
  }
}
