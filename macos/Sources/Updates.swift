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
