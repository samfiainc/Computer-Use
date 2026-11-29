import AppKit
import SwiftUI

/// State behind the SwiftUI second window. Changes are journaled unless `quiet`.
final class SwiftUIModel: ObservableObject {
    var quiet = false
    @Published var count = 0
    @Published var toggle = false { didSet { if toggle != oldValue { report("swiftui_toggle", toggle) } } }
    @Published var text = "" { didSet { if !quiet && text != oldValue { Journal.shared.log("text_change", ["id": "swiftui_text_field", "value": text]) } } }
    @Published var slider = 0.5 { didSet { if slider != oldValue { report("swiftui_slider", slider) } } }
    @Published var choice = 0 { didSet { if choice != oldValue { report("swiftui_picker", choice) } } }

    static let choices = ["Red", "Green", "Blue"]

    private func report(_ id: String, _ v: Any) {
        if !quiet { Journal.shared.log("action", ["id": id, "value": v]) }
    }

    func press() {
        count += 1
        Journal.shared.log("action", ["id": "swiftui_button", "value": count])
    }

    func reset() {
        quiet = true
        count = 0; toggle = false; text = ""; slider = 0.5; choice = 0
        quiet = false
    }

    /// Fixed frames (window content coordinates, top-left origin) of every SwiftUI element.
    static let frames: [(id: String, kind: String, role: String, frame: NSRect, behavior: String)] = [
        ("swiftui_title", "label", "AXStaticText", NSRect(x: 20, y: 20, width: 360, height: 24),
         "Static text \"SwiftUI Window\"."),
        ("swiftui_button", "push_button", "AXButton", NSRect(x: 20, y: 60, width: 160, height: 32),
         "Press: value (press count) +1, journals action."),
        ("swiftui_count_label", "label", "AXStaticText", NSRect(x: 200, y: 64, width: 180, height: 24),
         "Shows \"Count: N\" for swiftui_button."),
        ("swiftui_toggle", "checkbox", "AXCheckBox", NSRect(x: 20, y: 104, width: 200, height: 24),
         "Toggle \"SwiftUI Toggle\"; value bool, journals action."),
        ("swiftui_text_field", "text_field", "AXTextField", NSRect(x: 20, y: 140, width: 360, height: 24),
         "Text field; every edit journals text_change with the full value."),
        ("swiftui_slider", "slider", "AXSlider", NSRect(x: 20, y: 180, width: 360, height: 24),
         "Slider 0.0...1.0, initial 0.5; journals action on change."),
        ("swiftui_picker", "segmented", "AXRadioGroup", NSRect(x: 20, y: 220, width: 360, height: 28),
         "Segmented picker Red/Green/Blue; value = selected index."),
    ]

    func value(of id: String) -> Any {
        switch id {
        case "swiftui_title": return "SwiftUI Window"
        case "swiftui_button": return count
        case "swiftui_count_label": return "Count: \(count)"
        case "swiftui_toggle": return toggle
        case "swiftui_text_field": return text
        case "swiftui_slider": return slider
        case "swiftui_picker": return choice
        default: return NSNull()
        }
    }
}

struct SecondWindowView: View {
    @ObservedObject var model: SwiftUIModel
    let fontSize: CGFloat

    private func place<V: View>(_ id: String, _ v: V) -> some View {
        let f = SwiftUIModel.frames.first { $0.id == id }!.frame
        return v.frame(width: f.width, height: f.height, alignment: .leading)
            .position(x: f.midX, y: f.midY)
    }

    var body: some View {
        ZStack(alignment: .topLeading) {
            place("swiftui_title", Text("SwiftUI Window").font(.system(size: fontSize + 4, weight: .semibold))
                .accessibilityIdentifier("swiftui_title"))
            place("swiftui_button", Button("SwiftUI Button") { model.press() }
                .accessibilityIdentifier("swiftui_button"))
            place("swiftui_count_label", Text("Count: \(model.count)").accessibilityIdentifier("swiftui_count_label"))
            place("swiftui_toggle", Toggle("SwiftUI Toggle", isOn: $model.toggle)
                .toggleStyle(.checkbox).accessibilityIdentifier("swiftui_toggle"))
            place("swiftui_text_field", TextField("SwiftUI text", text: $model.text)
                .textFieldStyle(.roundedBorder).autocorrectionDisabled(true)
                .accessibilityIdentifier("swiftui_text_field"))
            place("swiftui_slider", Slider(value: $model.slider, in: 0...1).accessibilityIdentifier("swiftui_slider"))
            place("swiftui_picker", Picker("", selection: $model.choice) {
                ForEach(0..<SwiftUIModel.choices.count, id: \.self) { Text(SwiftUIModel.choices[$0]).tag($0) }
            }.pickerStyle(.segmented).labelsHidden().accessibilityIdentifier("swiftui_picker"))
        }
        .font(.system(size: fontSize))
        .frame(width: 400, height: 300, alignment: .topLeading)
    }
}
