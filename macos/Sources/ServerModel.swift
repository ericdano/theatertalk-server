import Foundation
import SwiftUI
import SystemConfiguration
import dnssd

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
  /// Network interfaces to serve on, by BSD name (en0); empty means all.
  var interfaces: [String] = []

  init() {}

  /// Missing keys keep their defaults, so settings saved by an older
  /// version still load.
  init(from decoder: Decoder) throws {
    let c = try decoder.container(keyedBy: CodingKeys.self)
    let d = ServerSettings()
    name = try c.decodeIfPresent(String.self, forKey: .name) ?? d.name
    port = try c.decodeIfPresent(UInt16.self, forKey: .port) ?? d.port
    password = try c.decodeIfPresent(String.self, forKey: .password) ?? d.password
    welcomeText = try c.decodeIfPresent(String.self, forKey: .welcomeText) ?? d.welcomeText
    maxUsers = try c.decodeIfPresent(UInt32.self, forKey: .maxUsers) ?? d.maxUsers
    startAtLaunch = try c.decodeIfPresent(Bool.self, forKey: .startAtLaunch) ?? d.startAtLaunch
    channels = try c.decodeIfPresent([SavedChannel].self, forKey: .channels) ?? d.channels
    interfaces = try c.decodeIfPresent([String].self, forKey: .interfaces) ?? d.interfaces
  }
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
  /// Interfaces the running server is limited to (empty: all).
  var activeInterfaces: [String] { runningSettings?.interfaces ?? settings.interfaces }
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
      needsRestart =
        r.name != settings.name || r.port != settings.port || r.maxUsers != settings.maxUsers
        || r.interfaces != settings.interfaces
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
      channels: s.channels.map { ChannelConfig(id: $0.id, parent: $0.parent, name: $0.name) },
      interfaces: s.interfaces)
    do {
      let srv = try LocalServer.start(config: config, dataDir: dataDirectory.path)
      server = srv
      runningSettings = s
      needsRestart = false
      errorMessage = nil
      bonjour.publish(name: s.name, port: srv.port(), interfaces: s.interfaces)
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
/// their local-network servers without typing an address. With chosen
/// interfaces it is announced on those only.
final class BonjourAdvertiser {
  private var refs: [DNSServiceRef] = []

  func publish(name: String, port: UInt16, interfaces: [String]) {
    stop()
    let indexes: [UInt32] = interfaces.isEmpty ? [0] : interfaces.map { if_nametoindex($0) }.filter { $0 != 0 }
    for index in indexes {
      var ref: DNSServiceRef?
      let err = DNSServiceRegister(
        &ref, 0, index, name, "_mumble._tcp", nil, nil, port.bigEndian, 0, nil,
        { _, _, error, _, _, _, _ in
          if error != kDNSServiceErr_NoError { NSLog("Bonjour registration failed: \(error)") }
        }, nil)
      guard err == kDNSServiceErr_NoError, let ref else {
        NSLog("Bonjour registration failed: \(err)")
        continue
      }
      DNSServiceSetDispatchQueue(ref, .main)
      refs.append(ref)
    }
  }

  func stop() {
    refs.forEach(DNSServiceRefDeallocate)
    refs = []
  }
}

/// A network interface the server can be limited to.
struct NetworkInterface: Identifiable, Hashable {
  /// BSD name, e.g. en0.
  let id: String
  /// "Ethernet", "Wi-Fi"…
  let displayName: String
  let ipv4: [String]

  /// Hardware ports macOS knows about, with their current IPv4 addresses.
  /// `keep` adds chosen interfaces that are currently missing.
  static func all(keeping keep: [String] = []) -> [NetworkInterface] {
    let addrs = LocalAddresses.ipv4ByInterface()
    var out: [NetworkInterface] = []
    if let list = SCNetworkInterfaceCopyAll() as? [SCNetworkInterface] {
      for i in list {
        guard let bsd = SCNetworkInterfaceGetBSDName(i) as String? else { continue }
        let name = SCNetworkInterfaceGetLocalizedDisplayName(i) as String? ?? bsd
        out.append(NetworkInterface(id: bsd, displayName: name, ipv4: addrs[bsd] ?? []))
      }
    }
    // Interfaces with an address but no hardware port (VPNs, bridges).
    for (bsd, ips) in addrs where !out.contains(where: { $0.id == bsd }) {
      out.append(NetworkInterface(id: bsd, displayName: bsd, ipv4: ips))
    }
    for bsd in keep where !out.contains(where: { $0.id == bsd }) {
      out.append(NetworkInterface(id: bsd, displayName: bsd, ipv4: []))
    }
    // Connected ones first, then by name.
    return out.sorted {
      ($0.ipv4.isEmpty ? 1 : 0, $0.displayName) < ($1.ipv4.isEmpty ? 1 : 0, $1.displayName)
    }
  }
}

/// The Mac's IPv4 addresses on local networks, for "connect to" hints.
enum LocalAddresses {
  /// IPv4 addresses to show, limited to `interfaces` unless empty.
  static func ipv4(on interfaces: [String] = []) -> [String] {
    let by = ipv4ByInterface()
    let names = interfaces.isEmpty ? Array(by.keys).sorted() : interfaces
    var result: [String] = []
    for n in names { for a in by[n] ?? [] where !result.contains(a) { result.append(a) } }
    return result
  }

  static func ipv4ByInterface() -> [String: [String]] {
    var result: [String: [String]] = [:]
    var ifaddr: UnsafeMutablePointer<ifaddrs>?
    guard getifaddrs(&ifaddr) == 0, let first = ifaddr else { return [:] }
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
        let name = String(cString: ptr.pointee.ifa_name)
        if !s.hasPrefix("169.254.") && !(result[name]?.contains(s) ?? false) { result[name, default: []].append(s) }
      }
    }
    return result
  }
}
