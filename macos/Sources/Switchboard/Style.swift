import SwiftUI

extension Color {
    static let attention = Color(nsColor: NSColor(name: nil) { appearance in
        appearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
            ? NSColor(srgbRed: 1, green: 0.72, blue: 0.30, alpha: 1)
            : NSColor(srgbRed: 0.56, green: 0.31, blue: 0, alpha: 1)
    })
}
