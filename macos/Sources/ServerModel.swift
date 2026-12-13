import Foundation
import SwiftUI

/// A channel as saved between launches. Ids stay stable so clients that
/// remember a channel find it again.
struct SavedChannel: Codable, Identifiable, Hashable {
  var id: UInt32
  var parent: UInt32
  var name: String
}

/// Settings saved between launches.
struct ServerSettings: Codable, Equatable {
  var name = "TheaterTalk"
  var port: UInt16 = 64738
  var password = ""
  var welcomeText = "Welcome to TheaterTalk!"
  var maxUsers: UInt32 = 50
  var startAtLaunch = false
  var channels: [SavedChannel] = [
    SavedChannel(id: 1, parent: 0, name: "Stage"),
    SavedChannel(id: 2, parent: 0, name: "Backstage"),
    SavedChannel(id: 3, parent: 0, name: "Booth"),
  ]
}

/// The app's state: settings, the running server, and its live status.
@MainActor
final class ServerModel: ObservableObject {
  @Published var settings: ServerSettings { didSet { save() } }
  @Published private(set) var server: LocalServer?
  @Published private(set) var status = ServerStatus(channels: [], users: [])
  @Published var errorMessage: String?
  /// Name or port changed while running: they apply after a restart.
  @Published private(set) var needsRestart = false

  private var timer: Timer?
  private let bonjour = BonjourAdvertiser()
  private var runningSettings: ServerSettings?
  private static let defaultsKey = "serverSettings"

  var isRunning: Bool { server != nil }
  var port: UInt16 { server?.port() ?? settings.port }
  var fingerprint: String { server?.certificateFingerprint() ?? "" }

  init() {
    initLogging()
    if let data = UserDefaults.standard.data(forKey: Self.defaultsKey),
      let saved = try? JSONDecoder().decode(ServerSettings.self, from: data)
    {
      settings = saved
    } else {
      settings = ServerSettings()
    }
    if settings.startAtLaunch { start() }
  }

  private func save() {
    if let data = try? JSONEncoder().encode(settings) {
      UserDefaults.standard.set(data, forKey: Self.defaultsKey)
    }
    if let r = runningSettings {
      needsRestart = r.name != settings.name || r.port != settings.port || r.maxUsers != settings.maxUsers
    }
  }

  /// Where the server certificate lives.
  private var dataDirectory: URL {
    let base = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
    let dir = base.appendingPathComponent("TheaterTalk Server", isDirectory: true)
    // Builds before the rename kept it here; reuse it so devices that
    // already trust the certificate keep doing so.
    let old = base.appendingPathComponent("Mumble Local Server", isDirectory: true)
    let fm = FileManager.default
    if !fm.fileExists(atPath: dir.path), fm.fileExists(atPath: old.path) {
      try? fm.copyItem(at: old, to: dir)
    }
    return dir
  }

  // MARK: - Running

  func start() {
    guard server == nil else { return }
    let s = settings
    let config = ServerConfig(
      name: s.name, port: s.port, password: s.password.isEmpty ? nil : s.password,
      welcomeText: s.welcomeText, maxUsers: s.maxUsers,
      channels: s.channels.map { ChannelConfig(id: $0.id, parent: $0.parent, name: $0.name) })
    do {
      let srv = try LocalServer.start(config: config, dataDir: dataDirectory.path)
      server = srv
      runningSettings = s
      needsRestart = false
      errorMessage = nil
      bonjour.publish(name: s.name, port: srv.port())
      refresh()
      timer = Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { [weak self] _ in
        Task { @MainActor in self?.refresh() }
      }
    } catch {
      errorMessage = "Could not start the server: \(error)"
    }
  }

  func stop() {
    timer?.invalidate()
    timer = nil
    bonjour.stop()
    server?.stop()
    server = nil
    runningSettings = nil
    needsRestart = false
    status = ServerStatus(channels: [], users: [])
  }

  func restart() {
    stop()
    start()
  }

  private func refresh() {
    guard let server else { return }
    status = server.status()
  }

  // MARK: - Channels

  /// Channels to show: live while running, saved otherwise.
  var channelRows: [ChannelRow] {
    if isRunning { return status.channels }
    return [ChannelRow(id: 0, parent: nil, name: settings.name)]
      + settings.channels.map { ChannelRow(id: $0.id, parent: $0.parent, name: $0.name) }
  }

  func addChannel(parent: UInt32, name: String) {
    let name = name.trimmingCharacters(in: .whitespaces)
    guard !name.isEmpty else { return }
    if let server {
      _ = server.addChannel(parent: parent, name: name)
      syncChannelsFromServer()
    } else {
      let id = (settings.channels.map(\.id).max() ?? 0) + 1
      settings.channels.append(SavedChannel(id: id, parent: parent, name: name))
    }
  }

  func renameChannel(_ id: UInt32, to name: String) {
    let name = name.trimmingCharacters(in: .whitespaces)
    guard !name.isEmpty else { return }
    if id == 0 {
      settings.name = name
      _ = server?.renameChannel(id: 0, name: name)
      return
    }
    if let server {
      _ = server.renameChannel(id: id, name: name)
      syncChannelsFromServer()
    } else if let i = settings.channels.firstIndex(where: { $0.id == id }) {
      settings.channels[i].name = name
    }
  }

  func removeChannel(_ id: UInt32) {
    guard id != 0 else { return }
    if let server {
      _ = server.removeChannel(id: id)
      syncChannelsFromServer()
    } else {
      var doomed: Set<UInt32> = [id]
      var grew = true
      while grew {
        grew = false
        for c in settings.channels where doomed.contains(c.parent) && !doomed.contains(c.id) {
          doomed.insert(c.id)
          grew = true
        }
      }
      settings.channels.removeAll { doomed.contains($0.id) }
    }
  }

  /// Saves the live channel tree so it comes back on the next start.
  private func syncChannelsFromServer() {
    guard let server else { return }
    let live = server.status()
    status = live
    settings.channels = live.channels.compactMap { c in
      guard let parent = c.parent else { return nil }
      return SavedChannel(id: c.id, parent: parent, name: c.name)
    }
  }

  // MARK: - Users

  func move(_ session: UInt32, to channel: UInt32) { _ = server?.moveUser(session: session, channel: channel) }
  func setMute(_ session: UInt32, _ on: Bool) { _ = server?.setServerMute(session: session, mute: on) }
  func setDeaf(_ session: UInt32, _ on: Bool) { _ = server?.setServerDeaf(session: session, deaf: on) }
  func kick(_ session: UInt32, reason: String) { _ = server?.kick(session: session, reason: reason) }
  func messageEveryone(_ text: String) {
    let text = text.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !text.isEmpty else { return }
    server?.broadcastMessage(text: text)
  }

  /// Live settings that need no restart.
  func applyLiveSettings() {
    server?.setPassword(password: settings.password.isEmpty ? nil : settings.password)
    server?.setWelcomeText(text: settings.welcomeText)
  }
}

/// Announces the server as `_mumble._tcp` so Mumble clients list it under
/// their local-network servers without typing an address.
final class BonjourAdvertiser: NSObject, NetServiceDelegate {
  private var service: NetService?

  func publish(name: String, port: UInt16) {
    stop()
    let s = NetService(domain: "local.", type: "_mumble._tcp.", name: name, port: Int32(port))
    s.delegate = self
    s.publish()
    service = s
  }

  func stop() {
    service?.stop()
    service = nil
  }

  func netService(_ sender: NetService, didNotPublish errorDict: [String: NSNumber]) {
    NSLog("Bonjour publish failed: \(errorDict)")
  }
}

/// The Mac's IPv4 addresses on local networks, for "connect to" hints.
enum LocalAddresses {
  static func ipv4() -> [String] {
    var result: [String] = []
    var ifaddr: UnsafeMutablePointer<ifaddrs>?
    guard getifaddrs(&ifaddr) == 0, let first = ifaddr else { return [] }
    defer { freeifaddrs(ifaddr) }
    for ptr in sequence(first: first, next: { $0.pointee.ifa_next }) {
      let flags = Int32(ptr.pointee.ifa_flags)
      guard let addr = ptr.pointee.ifa_addr, addr.pointee.sa_family == UInt8(AF_INET),
        flags & IFF_UP != 0, flags & IFF_LOOPBACK == 0
      else { continue }
      var host = [CChar](repeating: 0, count: Int(NI_MAXHOST))
      if getnameinfo(
        addr, socklen_t(addr.pointee.sa_len), &host, socklen_t(host.count), nil, 0, NI_NUMERICHOST) == 0
      {
        let s = String(cString: host)
        if !s.hasPrefix("169.254.") && !result.contains(s) { result.append(s) }
      }
    }
    return result
  }
}
