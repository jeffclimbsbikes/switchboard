import SwiftUI
import SwitchboardKit

extension Color {
    static let attention = Color(nsColor: NSColor(name: nil) { appearance in
        appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
            ? NSColor(srgbRed: 1, green: 0.72, blue: 0.30, alpha: 1)
            : NSColor(srgbRed: 0.56, green: 0.31, blue: 0, alpha: 1)
    })
}

/// A session's state as a shape and a color, so it does not rest on color alone.
struct StateMark: View {
    let state: String

    var body: some View {
        Image(systemName: symbol)
            .font(.system(size: 9, weight: .semibold))
            .foregroundStyle(color)
            .frame(width: 12, height: 12)
            .accessibilityLabel(word(state))
    }

    private var symbol: String {
        switch state {
        case "waiting": "exclamationmark.circle.fill"
        case "working": "circle.fill"
        case "starting": "circle.dotted"
        case "failed": "xmark.circle.fill"
        case "closed": "minus.circle"
        default: "circle"
        }
    }

    private var color: Color {
        switch state {
        case "waiting": .attention
        case "working": .green
        case "failed": .red
        default: .secondary
        }
    }
}

func word(_ state: String) -> String {
    switch state {
    case "waiting": "needs you"
    case "parked": "idle"
    default: state
    }
}

/// An empty, loading or unreachable screen: a picture, a sentence and what can be done.
struct Placeholder<Actions: View>: View {
    var symbol: String?
    let title: String
    var message: String?
    @ViewBuilder var actions: Actions

    var body: some View {
        VStack(spacing: 10) {
            if let symbol {
                Image(systemName: symbol).font(.system(size: 34, weight: .light)).foregroundStyle(.tertiary).accessibilityHidden(true)
            } else {
                ProgressView().controlSize(.small)
            }
            Text(title).font(.title3.weight(.semibold)).multilineTextAlignment(.center)
            if let message {
                Text(message).foregroundStyle(.secondary).multilineTextAlignment(.center).frame(maxWidth: 340).fixedSize(horizontal: false, vertical: true)
            }
            actions.padding(.top, 4)
        }
        .padding(24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }
}

extension Placeholder where Actions == EmptyView {
    init(symbol: String?, title: String, message: String? = nil) {
        self.init(symbol: symbol, title: title, message: message) { EmptyView() }
    }
}
