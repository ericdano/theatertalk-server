import AppKit
import SwiftUI

/// Light, dark or follow the system.
enum ThemeChoice: String, CaseIterable, Identifiable {
  case system, light, dark
  var id: Self { self }
  var label: String {
    switch self {
    case .system: "Match System"
    case .light: "Light"
    case .dark: "Dark"
    }
  }
  var nsAppearance: NSAppearance? {
    switch self {
    case .system: nil
    case .light: NSAppearance(named: .aqua)
    case .dark: NSAppearance(named: .darkAqua)
    }
  }
}

enum TextSize: String, CaseIterable, Identifiable {
  case small, standard, large, larger, largest
  var id: Self { self }
  var label: String {
    switch self {
    case .small: "Small"
    case .standard: "Standard"
    case .large: "Large"
    case .larger: "Larger"
    case .largest: "Largest"
    }
  }
  var scale: CGFloat {
    switch self {
    case .small: 0.9
    case .standard: 1
    case .large: 1.15
    case .larger: 1.3
    case .largest: 1.5
    }
  }
}

/// The app's colours and text size. Saved in UserDefaults; changes apply
/// at once.
@MainActor
final class Appearance: ObservableObject {
  static let defaultTalking = Color.green

  @Published var theme: ThemeChoice { didSet { save(); apply() } }
  /// nil: the system accent colour.
  @Published var accent: Color? { didSet { save() } }
  /// The circle behind someone who is talking.
  @Published var talking: Color { didSet { save() } }
  @Published var textSize: TextSize { didSet { save() } }

  private let defaults = UserDefaults.standard

  init() {
    theme = ThemeChoice(rawValue: defaults.string(forKey: "appearance.theme") ?? "") ?? .system
    accent = defaults.string(forKey: "appearance.accent").flatMap(Color.init(hex:))
    talking = defaults.string(forKey: "appearance.talking").flatMap(Color.init(hex:)) ?? Self.defaultTalking
    textSize = TextSize(rawValue: defaults.string(forKey: "appearance.textSize") ?? "") ?? .standard
    apply()
  }

  func resetToDefaults() {
    theme = .system
    accent = nil
    talking = Self.defaultTalking
    textSize = .standard
  }

  private func apply() {
    NSApp?.appearance = theme.nsAppearance
  }

  private func save() {
    defaults.set(theme.rawValue, forKey: "appearance.theme")
    defaults.set(accent?.hex, forKey: "appearance.accent")
    defaults.set(talking.hex, forKey: "appearance.talking")
    defaults.set(textSize.rawValue, forKey: "appearance.textSize")
  }
}

extension Color {
  /// "#RRGGBB".
  init?(hex: String) {
    let s = hex.trimmingCharacters(in: CharacterSet(charactersIn: "#"))
    guard s.count == 6, let v = UInt32(s, radix: 16) else { return nil }
    self.init(
      .sRGB, red: Double(v >> 16 & 0xFF) / 255, green: Double(v >> 8 & 0xFF) / 255,
      blue: Double(v & 0xFF) / 255)
  }

  var hex: String? {
    guard let c = NSColor(self).usingColorSpace(.sRGB) else { return nil }
    let r = Int((c.redComponent * 255).rounded()), g = Int((c.greenComponent * 255).rounded())
    let b = Int((c.blueComponent * 255).rounded())
    return String(format: "#%02X%02X%02X", r, g, b)
  }
}

// MARK: - Text size

private struct TextScaleKey: EnvironmentKey {
  static let defaultValue: CGFloat = 1
}

extension EnvironmentValues {
  /// Multiplies the main window's text sizes (Settings > Appearance).
  var textScale: CGFloat {
    get { self[TextScaleKey.self] }
    set { self[TextScaleKey.self] = newValue }
  }
}

/// macOS text styles don't follow a size setting, so the main window sets
/// its sizes from these (the system's defaults) times `textScale`.
private struct ScaledFont: ViewModifier {
  @Environment(\.textScale) private var scale
  let size: CGFloat
  let weight: Font.Weight

  func body(content: Content) -> some View {
    content.font(.system(size: size * scale, weight: weight))
  }
}

extension View {
  func scaledFont(_ style: Font.TextStyle, weight: Font.Weight = .regular) -> some View {
    let size: CGFloat =
      switch style {
      case .largeTitle: 26
      case .title: 22
      case .title2: 17
      case .title3: 15
      case .headline, .body: 13
      case .callout: 12
      case .subheadline: 11
      default: 10  // footnote, caption, caption2
      }
    return modifier(ScaledFont(size: size, weight: style == .headline && weight == .regular ? .bold : weight))
  }

  func scaledFont(size: CGFloat, weight: Font.Weight = .regular) -> some View {
    modifier(ScaledFont(size: size, weight: weight))
  }

  /// Applies the chosen accent colour and text size.
  func appearance(_ a: Appearance) -> some View {
    environment(\.textScale, a.textSize.scale)
      .tint(a.accent)
  }
}

// MARK: - Settings tab

struct AppearanceSettings: View {
  @ObservedObject var appearance: Appearance

  var body: some View {
    Form {
      Section {
        Picker("Appearance", selection: $appearance.theme) {
          ForEach(ThemeChoice.allCases) { Text($0.label).tag($0) }
        }
        .pickerStyle(.segmented)
      }
      Section {
        LabeledContent("Accent color") {
          HStack {
            if appearance.accent != nil {
              Button("Use System") { appearance.accent = nil }
            }
            ColorPicker(
              "Accent color",
              selection: Binding(
                get: { appearance.accent ?? .accentColor },
                set: { appearance.accent = $0 }),
              supportsOpacity: false
            )
            .labelsHidden()
          }
        }
        LabeledContent("Talking highlight") {
          HStack {
            if appearance.talking.hex != Appearance.defaultTalking.hex {
              Button("Default") { appearance.talking = Appearance.defaultTalking }
            }
            ColorPicker("Talking highlight", selection: $appearance.talking, supportsOpacity: false)
              .labelsHidden()
          }
        }
      } header: {
        Text("Colors")
      } footer: {
        Text("The accent color is used for buttons and selections. The talking highlight is the circle behind someone who is speaking.")
          .font(.caption).foregroundStyle(.secondary)
      }
      Section("Text size") {
        Picker("Text size", selection: $appearance.textSize) {
          ForEach(TextSize.allCases) { Text($0.label).tag($0) }
        }
        preview
      }
      Section {
        Button("Restore Defaults") { appearance.resetToDefaults() }
      }
    }
    .formStyle(.grouped)
  }

  /// A user row as the main window shows it.
  private var preview: some View {
    HStack(spacing: 8) {
      ZStack {
        Circle().fill(appearance.talking).frame(width: 22 * appearance.textSize.scale, height: 22 * appearance.textSize.scale)
        Image(systemName: "person.fill").scaledFont(size: 11).foregroundStyle(.white)
      }
      VStack(alignment: .leading, spacing: 1) {
        Text("Stage Manager").scaledFont(.body)
        Text("TheaterTalk 1.0.0 (iOS 26) · 192.168.1.40").scaledFont(.caption).foregroundStyle(.secondary)
      }
      Spacer()
      Button("Start") {}.buttonStyle(.borderedProminent).allowsHitTesting(false)
    }
    .environment(\.textScale, appearance.textSize.scale)
    .tint(appearance.accent)
    .padding(.vertical, 4)
  }
}
