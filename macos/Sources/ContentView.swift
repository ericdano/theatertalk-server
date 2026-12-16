import SwiftUI

struct ContentView: View {
  @EnvironmentObject var model: ServerModel
  @Environment(\.openSettings) private var openSettings
  @State private var broadcastText = ""
  @State private var showBroadcast = false

  var body: some View {
    VStack(spacing: 0) {
      StatusHeader()
      Divider()
      ChannelTreeView()
    }
    .scaledFont(.body)
    .frame(minWidth: 440, minHeight: 420)
    .toolbar {
      ToolbarItemGroup {
        Button {
          showBroadcast = true
        } label: {
          Label("Message everyone", systemImage: "megaphone")
        }
        .disabled(!model.isRunning || model.status.users.isEmpty)
        .help("Send a message to everyone connected")

        Button {
          openSettings()
          NSApp.activate()
        } label: {
          Label("Settings", systemImage: "gearshape")
        }
        .help("Server settings")
      }
    }
    .alert("Message everyone", isPresented: $showBroadcast) {
      TextField("Message", text: $broadcastText)
      Button("Send") {
        model.messageEveryone(broadcastText)
        broadcastText = ""
      }
      Button("Cancel", role: .cancel) { broadcastText = "" }
    }
    .alert(
      "Server error",
      isPresented: Binding(get: { model.errorMessage != nil }, set: { if !$0 { model.errorMessage = nil } })
    ) {
      Button("OK", role: .cancel) {}
    } message: {
      Text(model.errorMessage ?? "")
    }
  }
}

// MARK: - Header

struct StatusHeader: View {
  @EnvironmentObject var model: ServerModel

  var body: some View {
    HStack(alignment: .top, spacing: 14) {
      Circle()
        .fill(model.isRunning ? Color.green : Color.secondary.opacity(0.4))
        .frame(width: 12, height: 12)
        .padding(.top, 5)
      VStack(alignment: .leading, spacing: 4) {
        Text(model.settings.name).scaledFont(.title2, weight: .semibold)
        if model.isRunning {
          let addrs = LocalAddresses.ipv4(on: model.activeInterfaces)
          Text(
            addrs.isEmpty
              ? "Running on port \(model.port)"
              : "Connect to \(addrs.joined(separator: " or ")), port \(String(model.port))"
          )
          .textSelection(.enabled)
          .foregroundStyle(.secondary)
          Text("Visible on the local network as “\(model.settings.name)”")
            .scaledFont(.caption).foregroundStyle(.secondary)
          if !model.activeInterfaces.isEmpty {
            let names = NetworkInterface.all(keeping: model.activeInterfaces)
              .filter { model.activeInterfaces.contains($0.id) }.map(\.displayName)
            Label("Only on \(names.joined(separator: ", "))", systemImage: "network")
              .scaledFont(.caption).foregroundStyle(.secondary)
          }
          if model.needsRestart {
            Label("Restart to apply the new name, port, networks or user limit", systemImage: "arrow.clockwise")
              .scaledFont(.caption).foregroundStyle(.orange)
          }
        } else {
          Text("Stopped").foregroundStyle(.secondary)
        }
      }
      Spacer()
      VStack(alignment: .trailing, spacing: 6) {
        if model.isRunning {
          HStack {
            if model.needsRestart {
              Button("Restart") { model.restart() }
            }
            Button("Stop") { model.stop() }
          }
          Text("\(model.status.users.count) connected")
            .scaledFont(.caption).foregroundStyle(.secondary)
        } else {
          Button("Start") { model.start() }
            .buttonStyle(.borderedProminent)
            .keyboardShortcut(.defaultAction)
        }
      }
    }
    .padding(16)
  }
}

// MARK: - Channel tree

struct ChannelTreeView: View {
  @EnvironmentObject var model: ServerModel
  @EnvironmentObject var appearance: Appearance
  @Environment(\.textScale) private var textScale
  @State private var renaming: ChannelRow?
  @State private var newChannelParent: ChannelRow?
  @State private var nameField = ""
  @State private var kicking: UserRow?
  @State private var kickReason = ""

  var body: some View {
    let channels = model.channelRows
    List {
      ForEach(flatten(channels), id: \.channel.id) { item in
        channelRow(item.channel, depth: item.depth)
        ForEach(model.status.users.filter { $0.channel == item.channel.id }, id: \.session) { user in
          userRow(user, depth: item.depth + 1, channels: channels)
        }
      }
    }
    .listStyle(.inset)
    .safeAreaInset(edge: .bottom, spacing: 0) {
      VStack(spacing: 0) {
        Divider()
        HStack {
          Button {
            nameField = ""
            newChannelParent = channels.first { $0.id == 0 }
          } label: {
            Label("Add channel", systemImage: "plus")
          }
          Spacer()
          Text("Right-click a channel to add one inside it, rename or delete it")
            .scaledFont(.caption).foregroundStyle(.secondary)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
      }
      .background(.bar)
    }
    .alert("New channel", isPresented: Binding(get: { newChannelParent != nil }, set: { if !$0 { newChannelParent = nil } })) {
      TextField("Name", text: $nameField)
      Button("Add") {
        if let p = newChannelParent { model.addChannel(parent: p.id, name: nameField) }
        nameField = ""
      }
      Button("Cancel", role: .cancel) { nameField = "" }
    } message: {
      Text(newChannelParent?.id == 0 ? "A new channel at the top level" : "Inside “\(newChannelParent?.name ?? "")”")
    }
    .alert("Rename channel", isPresented: Binding(get: { renaming != nil }, set: { if !$0 { renaming = nil } })) {
      TextField("Name", text: $nameField)
      Button("Rename") {
        if let c = renaming { model.renameChannel(c.id, to: nameField) }
        nameField = ""
      }
      Button("Cancel", role: .cancel) { nameField = "" }
    }
    .alert("Disconnect \(kicking?.name ?? "")?", isPresented: Binding(get: { kicking != nil }, set: { if !$0 { kicking = nil } })) {
      TextField("Reason (optional)", text: $kickReason)
      Button("Disconnect", role: .destructive) {
        if let u = kicking { model.kick(u.session, reason: kickReason) }
        kickReason = ""
      }
      Button("Cancel", role: .cancel) { kickReason = "" }
    } message: {
      Text("They can reconnect afterwards.")
    }
  }

  private struct Item {
    let channel: ChannelRow
    let depth: Int
  }

  private func flatten(_ channels: [ChannelRow]) -> [Item] {
    var out: [Item] = []
    func walk(_ id: UInt32, _ depth: Int) {
      guard let c = channels.first(where: { $0.id == id }) else { return }
      out.append(Item(channel: c, depth: depth))
      for child in channels.filter({ $0.parent == id }).sorted(by: { $0.name.localizedStandardCompare($1.name) == .orderedAscending }) {
        walk(child.id, depth + 1)
      }
    }
    walk(0, 0)
    return out
  }

  private func channelRow(_ c: ChannelRow, depth: Int) -> some View {
    let count = model.status.users.filter { $0.channel == c.id }.count
    return HStack {
      Image(systemName: c.id == 0 ? "server.rack" : "number")
        .foregroundStyle(.secondary)
        .frame(width: 18)
      Text(c.name).fontWeight(c.id == 0 ? .semibold : .medium)
      Spacer()
      if count > 0 {
        Text("\(count)").foregroundStyle(.secondary).monospacedDigit()
      }
    }
    .padding(.leading, CGFloat(depth) * 18)
    .contextMenu {
      Button("New channel inside…") {
        nameField = ""
        newChannelParent = c
      }
      Button(c.id == 0 ? "Rename server…" : "Rename…") {
        nameField = c.name
        renaming = c
      }
      if c.id != 0 {
        Divider()
        Button("Delete channel", role: .destructive) { model.removeChannel(c.id) }
      }
    }
  }

  /// How this device's voice travels: UDP normally, TCP when UDP is lossy
  /// or blocked.
  private func transportBadge(_ u: UserRow) -> some View {
    let (label, color, help): (String, Color, String) =
      u.voiceOverUdp
      ? ("UDP", .secondary, "Voice over UDP: the normal, fastest path.")
      : u.voiceHeldOnTcp
        ? ("TCP", .orange,
           "Voice moved to TCP because this device's Wi-Fi was losing packets. "
             + "TCP doesn't drop audio but can lag on a busy network. "
             + "The server tries UDP again after a minute or more.")
        : ("TCP", .yellow,
           "Voice over TCP: UDP isn't getting through for this device yet "
             + "(normal for a few seconds after joining).")
    return Text(label)
      .scaledFont(.caption2, weight: .semibold).monospaced()
      .padding(.horizontal, 5).padding(.vertical, 1)
      .foregroundStyle(color)
      .overlay(Capsule().strokeBorder(color.opacity(0.6)))
      .help(help)
      .accessibilityLabel(u.voiceOverUdp ? "Voice over UDP" : "Voice over TCP")
  }

  private func userRow(_ u: UserRow, depth: Int, channels: [ChannelRow]) -> some View {
    HStack(spacing: 8) {
      ZStack {
        Circle()
          .fill(u.talking ? appearance.talking : Color.secondary.opacity(0.18))
          .frame(width: 22 * textScale, height: 22 * textScale)
        Image(systemName: "person.fill")
          .scaledFont(size: 11)
          .foregroundStyle(u.talking ? .white : .secondary)
      }
      .animation(.easeOut(duration: 0.12), value: u.talking)
      VStack(alignment: .leading, spacing: 1) {
        Text(u.name)
        Text("\(u.client) · \(u.address)")
          .scaledFont(.caption).foregroundStyle(.secondary)
          .lineLimit(1)
      }
      Spacer()
      transportBadge(u)
      if u.serverMute || u.selfMute {
        Image(systemName: "mic.slash.fill")
          .foregroundStyle(u.serverMute ? .red : .secondary)
          .help(u.serverMute ? "Muted by the server" : "Muted themselves")
      }
      if u.serverDeaf || u.selfDeaf {
        Image(systemName: "speaker.slash.fill")
          .foregroundStyle(u.serverDeaf ? .red : .secondary)
          .help(u.serverDeaf ? "Deafened by the server" : "Deafened themselves")
      }
    }
    .padding(.leading, CGFloat(depth) * 18)
    .contextMenu {
      Menu("Move to") {
        ForEach(channels, id: \.id) { c in
          Button(c.name) { model.move(u.session, to: c.id) }.disabled(c.id == u.channel)
        }
      }
      Button(u.serverMute ? "Unmute" : "Mute") { model.setMute(u.session, !u.serverMute) }
      Button(u.serverDeaf ? "Undeafen" : "Deafen") { model.setDeaf(u.session, !u.serverDeaf) }
      Divider()
      Button("Disconnect…", role: .destructive) {
        kickReason = ""
        kicking = u
      }
    }
  }
}

// MARK: - Settings

/// The Settings window: Settings… in the app menu, or the toolbar's gear.
struct SettingsWindow: View {
  @ObservedObject var updates: Updates
  @ObservedObject var appearance: Appearance

  var body: some View {
    TabView {
      SettingsSheet()
        .tabItem { Label("Server", systemImage: "server.rack") }
      AppearanceSettings(appearance: appearance)
        .frame(width: 480, height: 520)
        .tabItem { Label("Appearance", systemImage: "paintpalette") }
      UpdatesSettings(updates: updates)
        .frame(width: 480, height: 360)
        .tabItem { Label("Updates", systemImage: "arrow.down.circle") }
    }
  }
}

struct SettingsSheet: View {
  @EnvironmentObject var model: ServerModel
  @Environment(\.dismiss) private var dismiss
  @State private var draft = ServerSettings()
  @State private var portText = ""
  @State private var limitNetworks = false
  @State private var available: [NetworkInterface] = []

  private var port: UInt16? {
    guard let p = UInt16(portText.trimmingCharacters(in: .whitespaces)), p > 0 else { return nil }
    return p
  }
  private var canSave: Bool { port != nil && !(limitNetworks && draft.interfaces.isEmpty) }

  var body: some View {
    VStack(alignment: .leading, spacing: 0) {
      Form {
        Section("Server") {
          TextField("Name", text: $draft.name)
          Stepper("Up to \(draft.maxUsers) people", value: $draft.maxUsers, in: 1...500)
          Toggle("Start the server when the app opens", isOn: $draft.startAtLaunch)
        }
        Section {
          Picker("Listen on", selection: $limitNetworks) {
            Text("All networks").tag(false)
            Text("Only the networks ticked below").tag(true)
          }
          .pickerStyle(.radioGroup)
          if limitNetworks {
            ForEach(available) { i in
              Toggle(isOn: Binding(
                get: { draft.interfaces.contains(i.id) },
                set: { on in
                  draft.interfaces.removeAll { $0 == i.id }
                  if on { draft.interfaces.append(i.id) }
                })
              ) {
                VStack(alignment: .leading, spacing: 1) {
                  Text("\(i.displayName) (\(i.id))")
                  Text(i.ipv4.isEmpty ? "Not connected" : i.ipv4.joined(separator: ", "))
                    .scaledFont(.caption).foregroundStyle(.secondary)
                }
              }
            }
          }
          TextField("Port", text: $portText)
            .foregroundStyle(port == nil ? .red : .primary)
        } header: {
          Text("Network")
        } footer: {
          Text(
            limitNetworks
              ? "Devices on other networks cannot connect or see the server. A ticked network that is not connected yet is used as soon as it is. Port: devices connect to this number (standard: 64738). Changes apply after a restart."
              : "Port: devices connect to this number (standard: 64738). Changes apply after a restart."
          )
          .scaledFont(.caption).foregroundStyle(.secondary)
        }
        Section {
          SecureField("Password", text: $draft.password)
        } header: {
          Text("Password")
        } footer: {
          Text("Leave empty to let anyone on your network join.").scaledFont(.caption).foregroundStyle(.secondary)
        }
        Section("Welcome message") {
          TextEditor(text: $draft.welcomeText)
            .frame(minHeight: 70)
            .font(.body)
        }
        if model.isRunning, !model.fingerprint.isEmpty {
          Section {
            Text(formatFingerprint(model.fingerprint))
              .font(.system(.caption, design: .monospaced))
              .textSelection(.enabled)
          } header: {
            Text("Certificate")
          } footer: {
            Text("Devices ask you to trust this the first time they connect. Check that the fingerprint matches.")
              .scaledFont(.caption).foregroundStyle(.secondary)
          }
        }
      }
      .formStyle(.grouped)
      HStack {
        Spacer()
        Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
        Button("Save") {
          if let port { draft.port = port }
          if !limitNetworks { draft.interfaces = [] }
          draft.channels = model.settings.channels
          model.settings = draft
          model.applyLiveSettings()
          dismiss()
        }
        .keyboardShortcut(.defaultAction)
        .disabled(!canSave)
      }
      .padding()
    }
    .frame(width: 480, height: 640)
    .onAppear {
      draft = model.settings
      portText = String(draft.port)
      limitNetworks = !draft.interfaces.isEmpty
      available = NetworkInterface.all(keeping: draft.interfaces)
    }
  }

  private func formatFingerprint(_ hex: String) -> String {
    var pairs: [String] = []
    var i = hex.startIndex
    while i < hex.endIndex {
      let j = hex.index(i, offsetBy: 2, limitedBy: hex.endIndex) ?? hex.endIndex
      pairs.append(String(hex[i..<j]))
      i = j
    }
    // Two lines of 16 bytes.
    let half = pairs.count / 2
    return pairs[..<half].joined(separator: ":") + "\n" + pairs[half...].joined(separator: ":")
  }
}
