import AppKit

/// The menu bar item's icon: a template image (black on a clear background), so the system
/// colours it for a light or a dark menu bar. It is a filled glyph in the manner of SF
/// Symbols' ".fill" variants: the DSA window as one solid shape with its title bar line and
/// inner panel knocked out, and two round-capped antennae.
///
/// DSA.app carries the image as `MenuBarTemplate.png` and `MenuBarTemplate@2x.png`, rendered
/// from `subsystems/dsa/host/brand/menubar-template.svg`. A copy of the app run outside its bundle draws the
/// same shape here instead.
enum MenuBarIcon {
    static let template: NSImage = {
        let image = Bundle.main.image(forResource: "MenuBarTemplate") ?? drawn()
        image.size = NSSize(width: 18, height: 18)
        image.isTemplate = true
        image.accessibilityDescription = "DSA"
        return image
    }()

    /// The glyph on the 18 point grid of its master SVG.
    private static func drawn() -> NSImage {
        NSImage(size: NSSize(width: 18, height: 18), flipped: true) { _ in
            NSColor.black.setStroke()
            NSColor.black.setFill()
            let antennae = NSBezierPath()
            antennae.move(to: NSPoint(x: 6.5, y: 5.25))
            antennae.line(to: NSPoint(x: 5, y: 2.5))
            antennae.move(to: NSPoint(x: 11.5, y: 5.25))
            antennae.line(to: NSPoint(x: 13, y: 2.5))
            antennae.lineWidth = 1.5
            antennae.lineCapStyle = .round
            antennae.stroke()
            let body = NSBezierPath(roundedRect: NSRect(x: 1.75, y: 4.75, width: 14.5, height: 10.75), xRadius: 2.75, yRadius: 2.75)
            body.append(NSBezierPath(rect: NSRect(x: 1.75, y: 8, width: 14.5, height: 1)))
            body.append(NSBezierPath(roundedRect: NSRect(x: 4.25, y: 10.75, width: 9.5, height: 1.5), xRadius: 0.75, yRadius: 0.75))
            body.windingRule = .evenOdd
            body.fill()
            return true
        }
    }
}
