// Lists CoreGraphics windows owned by the mgo desktop spike binaries.
//
// Usage: swift tools/window_list.swift [owner-prefix]
//
// Prints one line per matching window:
//   window_id=<n> owner=<name> title=<title> pid=<pid> layer=<n> onscreen=<bool>
//   width=<n> height=<n> x=<n> y=<n>
//
// Width and height are printed as plain integers so a shell caller can select a
// window that is actually realized, without parsing the bounds dictionary.
//
// This exists because the spike evidence has to be captured on a build machine whose
// console session is locked: agent-desktop's accessibility snapshot and screenshot paths
// both fail there (the global window inventory cannot stabilize, and the console session
// is not exposed through accessibility), while CGWindowList still reports the windows and
// `screencapture -l <window-id>` still returns the window's own pixels.

import Cocoa
import CoreGraphics

let prefix = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "mgo-desktop"
let info = CGWindowListCopyWindowInfo(.optionAll, kCGNullWindowID) as? [[String: Any]] ?? []
for window in info {
    let number = window[kCGWindowNumber as String] as? Int ?? -1
    let owner = window[kCGWindowOwnerName as String] as? String ?? ""
    let name = window[kCGWindowName as String] as? String ?? ""
    guard owner.hasPrefix(prefix) else { continue }
    let layer = window[kCGWindowLayer as String] as? Int ?? -1
    let onscreen = window[kCGWindowIsOnscreen as String] as? Bool ?? false
    let bounds = window[kCGWindowBounds as String] as? [String: Any] ?? [:]
    let pid = window[kCGWindowOwnerPID as String] as? Int ?? -1
    let width = bounds["Width"] as? Int ?? 0
    let height = bounds["Height"] as? Int ?? 0
    let x = bounds["X"] as? Int ?? 0
    let y = bounds["Y"] as? Int ?? 0
    print("window_id=\(number) owner=\(owner) title=\(name) pid=\(pid) layer=\(layer) onscreen=\(onscreen) width=\(width) height=\(height) x=\(x) y=\(y)")
}
