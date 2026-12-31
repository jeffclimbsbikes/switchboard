import AppKit

/// Placeholder menu bar mark, until the real icon arrives as an asset.
enum Glyph {
    static func menuBar(badge: Bool) -> NSImage {
        let image = NSImage(size: NSSize(width: 18, height: 16), flipped: false) { _ in
            NSColor.black.set()
            let cord = NSBezierPath()
            cord.lineWidth = 1.8
            cord.lineCapStyle = .round
            cord.move(to: NSPoint(x: 4, y: 12))
            cord.line(to: NSPoint(x: 4, y: 8))
            cord.appendArc(withCenter: NSPoint(x: 9, y: 8), radius: 5, startAngle: 180, endAngle: 360)
            cord.line(to: NSPoint(x: 14, y: 12))
            cord.stroke()
            for x in [4.0, 14.0] {
                NSBezierPath(ovalIn: NSRect(x: x - 2.2, y: 10.3, width: 4.4, height: 4.4)).fill()
            }
            if badge {
                NSGraphicsContext.current?.compositingOperation = .clear
                NSBezierPath(ovalIn: NSRect(x: 9.5, y: 7.5, width: 9, height: 9)).fill()
                NSGraphicsContext.current?.compositingOperation = .sourceOver
                NSBezierPath(ovalIn: NSRect(x: 11, y: 9, width: 6.5, height: 6.5)).fill()
            }
            return true
        }
        image.isTemplate = true
        image.accessibilityDescription = badge ? "Switchboard, something needs you" : "Switchboard"
        return image
    }
}
