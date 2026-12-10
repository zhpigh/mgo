import AppKit
import Foundation

// Self-contained isolated macOS Cocoa scratch window for zero-side-effect A1 verification.
// - Borderless floating window positioned at a known CoreGraphics top-left rect
// - Accepts first mouse and keyboard focus without touching any user application
// - Emits newline-delimited JSON events on stdout for every native mouse/key event received
// - Exits cleanly on stdin EOF, SIGTERM/SIGINT, or watchdog timeout

func nowMs() -> Int64 {
    Int64((Date().timeIntervalSince1970 * 1000.0).rounded())
}

func emitJson(_ obj: [String: Any]) {
    guard let data = try? JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys]),
          let line = String(data: data, encoding: .utf8)
    else { return }
    FileHandle.standardOutput.write(Data((line + "\n").utf8))
    fflush(stdout)
}

func primaryDisplayHeight() -> CGFloat {
    NSScreen.screens.first?.frame.height ?? 900.0
}

final class ScratchWindow: NSWindow {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { true }
}

final class ScratchView: NSView {
    private var clickCount: Int = 0
    private var dragCount: Int = 0
    private var keyCount: Int = 0
    private var colorStep: Int = 0
    private var accumulatedText: String = ""

    private let palette: [NSColor] = [
        NSColor(calibratedRed: 0.08, green: 0.72, blue: 0.65, alpha: 1.0), // teal
        NSColor(calibratedRed: 0.96, green: 0.62, blue: 0.04, alpha: 1.0), // amber
        NSColor(calibratedRed: 0.93, green: 0.27, blue: 0.42, alpha: 1.0), // rose
        NSColor(calibratedRed: 0.22, green: 0.74, blue: 0.97, alpha: 1.0), // sky
        NSColor(calibratedRed: 0.65, green: 0.33, blue: 0.97, alpha: 1.0), // violet
        NSColor(calibratedRed: 0.13, green: 0.77, blue: 0.37, alpha: 1.0), // emerald
    ]

    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    private func toCgPoint(_ event: NSEvent) -> (Int, Int) {
        let winPt = event.locationInWindow
        let scrPt = window?.convertPoint(toScreen: winPt) ?? winPt
        let cgX = Int(scrPt.x.rounded())
        let cgY = Int((primaryDisplayHeight() - scrPt.y).rounded())
        return (cgX, cgY)
    }

    override func draw(_ dirtyRect: NSRect) {
        NSColor(calibratedRed: 0.06, green: 0.09, blue: 0.16, alpha: 1.0).setFill()
        bounds.fill()

        // Outer border
        NSColor(calibratedRed: 0.22, green: 0.74, blue: 0.97, alpha: 0.85).setStroke()
        let border = NSBezierPath(rect: bounds.insetBy(dx: 2, dy: 2))
        border.lineWidth = 3
        border.stroke()

        // Large high-contrast indicator block (> 30,000 px) that flips color on every native event
        let swatchRect = NSRect(
            x: (bounds.width - 280) / 2,
            y: (bounds.height - 130) / 2,
            width: 280,
            height: 130
        )
        palette[colorStep % palette.count].setFill()
        NSBezierPath(roundedRect: swatchRect, xRadius: 12, yRadius: 12).fill()

        let attrs: [NSAttributedString.Key: Any] = [
            .font: NSFont.monospacedSystemFont(ofSize: 14, weight: .bold),
            .foregroundColor: NSColor.white,
        ]
        let title = "mgo A1 Isolated Scratch Surface"
        title.draw(at: NSPoint(x: 20, y: bounds.height - 34), withAttributes: attrs)

        let stats = "clicks=\(clickCount) drags=\(dragCount) keys=\(keyCount) step=\(colorStep)"
        stats.draw(at: NSPoint(x: 20, y: 18), withAttributes: attrs)

        let textAttrs: [NSAttributedString.Key: Any] = [
            .font: NSFont.monospacedSystemFont(ofSize: 18, weight: .heavy),
            .foregroundColor: NSColor.black,
        ]
        let displayText = accumulatedText.isEmpty ? "READY" : accumulatedText
        displayText.draw(at: NSPoint(x: swatchRect.minX + 16, y: swatchRect.midY - 12), withAttributes: textAttrs)
    }

    override func mouseDown(with event: NSEvent) {
        NSApp.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
        window?.makeFirstResponder(self)
        clickCount += 1
        colorStep += 1
        needsDisplay = true
        displayIfNeeded()
        let (cgX, cgY) = toCgPoint(event)
        emitJson([
            "event": "mouse_down",
            "cg_x": cgX,
            "cg_y": cgY,
            "click_count": clickCount,
            "color_step": colorStep,
            "ts_ms": nowMs(),
        ])
    }

    override func mouseUp(with event: NSEvent) {
        let (cgX, cgY) = toCgPoint(event)
        emitJson([
            "event": "mouse_up",
            "cg_x": cgX,
            "cg_y": cgY,
            "ts_ms": nowMs(),
        ])
    }

    override func mouseDragged(with event: NSEvent) {
        dragCount += 1
        colorStep += 1
        needsDisplay = true
        displayIfNeeded()
        let (cgX, cgY) = toCgPoint(event)
        emitJson([
            "event": "mouse_dragged",
            "cg_x": cgX,
            "cg_y": cgY,
            "drag_count": dragCount,
            "color_step": colorStep,
            "ts_ms": nowMs(),
        ])
    }

    override func keyDown(with event: NSEvent) {
        let chars = event.characters ?? ""
        keyCount += 1
        colorStep += 1
        accumulatedText.append(chars)
        needsDisplay = true
        displayIfNeeded()
        emitJson([
            "event": "key_down",
            "chars": chars,
            "key_code": Int(event.keyCode),
            "key_count": keyCount,
            "accumulated_text": accumulatedText,
            "color_step": colorStep,
            "ts_ms": nowMs(),
        ])
    }
}

final class AppDelegate: NSObject, NSApplicationDelegate {
    private var window: ScratchWindow?
    private let cgRect: NSRect
    private let timeoutSecs: TimeInterval
    private var sigTermSource: DispatchSourceSignal?
    private var sigIntSource: DispatchSourceSignal?

    init(cgRect: NSRect, timeoutSecs: TimeInterval) {
        self.cgRect = cgRect
        self.timeoutSecs = timeoutSecs
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let h = primaryDisplayHeight()
        let appKitRect = NSRect(
            x: cgRect.origin.x,
            y: h - cgRect.origin.y - cgRect.size.height,
            width: cgRect.size.width,
            height: cgRect.size.height
        )

        let win = ScratchWindow(
            contentRect: appKitRect,
            styleMask: [.borderless],
            backing: .buffered,
            defer: false
        )
        win.level = .floating
        win.isOpaque = true
        win.hasShadow = true
        win.isReleasedWhenClosed = false
        win.collectionBehavior = [.canJoinAllSpaces, .transient]

        let view = ScratchView(frame: NSRect(origin: .zero, size: appKitRect.size))
        win.contentView = view
        win.initialFirstResponder = view

        NSApp.activate(ignoringOtherApps: true)
        win.makeKeyAndOrderFront(nil)
        win.makeFirstResponder(view)
        view.displayIfNeeded()
        self.window = win

        // Watch stdin EOF / quit so the scratch window ALWAYS exits with its parent
        DispatchQueue.global(qos: .utility).async {
            while let line = readLine() {
                if line.trimmingCharacters(in: .whitespacesAndNewlines) == "quit" {
                    break
                }
            }
            DispatchQueue.main.async {
                NSApp.terminate(nil)
            }
        }

        // Clean exit on SIGTERM / SIGINT
        signal(SIGTERM, SIG_IGN)
        let term = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
        term.setEventHandler { NSApp.terminate(nil) }
        term.resume()
        self.sigTermSource = term

        signal(SIGINT, SIG_IGN)
        let intr = DispatchSource.makeSignalSource(signal: SIGINT, queue: .main)
        intr.setEventHandler { NSApp.terminate(nil) }
        intr.resume()
        self.sigIntSource = intr

        // Hard safety watchdog
        DispatchQueue.main.asyncAfter(deadline: .now() + timeoutSecs) {
            NSApp.terminate(nil)
        }

        // Emit ready JSON once WindowServer has composited the window
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.2) {
            let actual = win.frame
            let actualCgX = Int(actual.origin.x.rounded())
            let actualCgY = Int((h - actual.origin.y - actual.size.height).rounded())
            let actualW = Int(actual.size.width.rounded())
            let actualH = Int(actual.size.height.rounded())
            let cx = actualCgX + actualW / 2
            let cy = actualCgY + actualH / 2
            emitJson([
                "event": "ready",
                "cg_rect": [actualCgX, actualCgY, actualW, actualH],
                "center": [cx, cy],
                "pid": Int(ProcessInfo.processInfo.processIdentifier),
                "is_key": win.isKeyWindow,
                "ts_ms": nowMs(),
            ])
        }
    }
}

// Parse optional CLI args: --rect x,y,w,h --timeout secs
var cgRect = NSRect(x: 120, y: 120, width: 420, height: 260)
var timeoutSecs: TimeInterval = 60.0
let args = CommandLine.arguments
var i = 1
while i < args.count {
    if args[i] == "--rect", i + 1 < args.count {
        let parts = args[i + 1].split(separator: ",").compactMap { Double($0) }
        if parts.count == 4 {
            cgRect = NSRect(x: parts[0], y: parts[1], width: parts[2], height: parts[3])
        }
        i += 2
    } else if args[i] == "--timeout", i + 1 < args.count {
        if let t = Double(args[i + 1]), t > 0 {
            timeoutSecs = min(t, 180.0)
        }
        i += 2
    } else {
        i += 1
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let delegate = AppDelegate(cgRect: cgRect, timeoutSecs: timeoutSecs)
app.delegate = delegate
app.run()
