import AppKit

/// The menu bar mark: an S-shaped cord with a ring at each end. A filled dot in place of the top ring means
/// something needs you.
enum Glyph {
    static func menuBar(badge: Bool) -> NSImage {
        let image = NSImage(size: NSSize(width: 18, height: 18), flipped: true) { _ in
            NSColor.black.set()
            let cord = NSBezierPath()
            cord.lineWidth = 1.7
            cord.lineCapStyle = .round
            cord.lineJoinStyle = .round
            cord.move(to: NSPoint(x: 11.4, y: 3.5))
            cord.curve(to: NSPoint(x: 4.6, y: 5.8), controlPoint1: NSPoint(x: 9, y: 2.2), controlPoint2: NSPoint(x: 4.6, y: 2.6))
            cord.curve(to: NSPoint(x: 13.4, y: 12.2), controlPoint1: NSPoint(x: 4.6, y: 9.2), controlPoint2: NSPoint(x: 13.4, y: 8.8))
            cord.curve(to: NSPoint(x: 6.6, y: 14.5), controlPoint1: NSPoint(x: 13.4, y: 15.4), controlPoint2: NSPoint(x: 9, y: 15.8))
            cord.stroke()
            ring(at: NSPoint(x: 4.3, y: 13.5))
            if badge {
                NSGraphicsContext.current?.compositingOperation = .clear
                disc(at: NSPoint(x: 14, y: 4.2), radius: 5).fill()
                NSGraphicsContext.current?.compositingOperation = .sourceOver
                disc(at: NSPoint(x: 14, y: 4.2), radius: 3.6).fill()
            } else {
                ring(at: NSPoint(x: 13.7, y: 4.5))
            }
            return true
        }
        image.isTemplate = true
        image.accessibilityDescription = badge ? "Switchboard, something needs you" : "Switchboard"
        return image
    }

    private static func disc(at center: NSPoint, radius: CGFloat) -> NSBezierPath {
        NSBezierPath(ovalIn: NSRect(x: center.x - radius, y: center.y - radius, width: radius * 2, height: radius * 2))
    }

    /// The ring's inside is emptied, so the cord's end does not show through it.
    private static func ring(at center: NSPoint) {
        NSGraphicsContext.current?.compositingOperation = .clear
        disc(at: center, radius: 2.1).fill()
        NSGraphicsContext.current?.compositingOperation = .sourceOver
        let path = disc(at: center, radius: 2.1)
        path.lineWidth = 1.5
        path.stroke()
    }
}
