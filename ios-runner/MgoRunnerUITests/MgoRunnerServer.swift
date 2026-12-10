// Clean-room MIT/Apache-2.0 Apple XCUITest device-level control runner for mgo.
// Zero third-party dependencies: uses only Apple XCTest, UIKit, Foundation, and Network.framework.
import Foundation
import Network
import UIKit
import XCTest

private struct TapRequest: Decodable {
    let x: Double
    let y: Double
    let frame_width: Double?
    let frame_height: Double?
}

private struct SwipeRequest: Decodable {
    let x1: Double
    let y1: Double
    let x2: Double
    let y2: Double
    let duration_ms: Double?
    let frame_width: Double?
    let frame_height: Double?
}

private struct KeyRequest: Decodable {
    let key: String
}

private struct TextRequest: Decodable {
    let text: String
}

private struct LaunchRequest: Decodable {
    let bundle_id: String
}

private struct UiNodePayload: Encodable {
    let id: String
    let text: String
    let class_name: String
    let bounds: [Int]
    let clickable: Bool
}

private struct TreeResponse: Encodable {
    let screen_points: [String: Double]
    let scale: Double
    let nodes: [UiNodePayload]
}

final class MgoRunnerServerTests: XCTestCase {
    private var listener: NWListener?
    private let netQueue = DispatchQueue(label: "com.mgo.iosrunner.net")
    private var activeBundleId: String = "com.apple.springboard"
    private var keepRunning = true

    private static let maxHeaderBytes = 16 * 1024
    private static let maxBodyBytes = 1_048_576
    private static let readTimeoutSec: TimeInterval = 5.0

    override func setUp() {
        super.setUp()
        continueAfterFailure = true
    }

    func testRunMgoControlServer() throws {
        let portNum: UInt16 = UInt16(ProcessInfo.processInfo.environment["MGO_RUNNER_PORT"] ?? "") ?? 8187
        guard let port = NWEndpoint.Port(rawValue: portNum) else {
            XCTFail("Invalid MGO_RUNNER_PORT")
            return
        }

        // Bind strictly to device loopback (127.0.0.1) so Wi-Fi/LAN peers can never reach the runner.
        // macOS connects over USB via /var/run/usbmuxd, which forwards directly to device loopback.
        let params = NWParameters.tcp
        params.allowLocalEndpointReuse = true
        params.requiredLocalEndpoint = NWEndpoint.hostPort(host: .ipv4(.loopback), port: port)
        let nwListener = try NWListener(using: params)
        self.listener = nwListener

        nwListener.stateUpdateHandler = { state in
            switch state {
            case .ready:
                NSLog("MGO_IOS_RUNNER_READY loopback=127.0.0.1 port=%u", portNum)
            case .failed(let err):
                NSLog("MGO_IOS_RUNNER_FAILED err=%@", String(describing: err))
            default:
                break
            }
        }

        nwListener.newConnectionHandler = { [weak self] conn in
            self?.handleConnection(conn)
        }
        nwListener.start(queue: netQueue)

        // Pump main RunLoop so main-thread XCTest API calls execute promptly without blocking.
        while keepRunning {
            autoreleasepool {
                RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: 0.05))
            }
        }
        nwListener.cancel()
    }

    private static func isLoopbackEndpoint(_ endpoint: NWEndpoint) -> Bool {
        guard case let .hostPort(host, _) = endpoint else { return false }
        switch host {
        case .ipv4(let v4):
            let bytes = v4.rawValue
            return bytes.count == 4 && bytes[0] == 127
        case .ipv6(let v6):
            if v6 == .loopback { return true }
            let bytes = v6.rawValue
            if bytes.count == 16
                && bytes[0..<10].allSatisfy({ $0 == 0 })
                && bytes[10] == 0xff
                && bytes[11] == 0xff
                && bytes[12] == 127
            {
                return true
            }
            return false
        case .name(let name, _):
            let lower = name.lowercased()
            return lower == "localhost" || lower == "127.0.0.1" || lower == "::1"
        @unknown default:
            return false
        }
    }

    private func handleConnection(_ conn: NWConnection) {
        guard Self.isLoopbackEndpoint(conn.endpoint) else {
            NSLog("MGO_IOS_RUNNER_REJECT_NON_LOOPBACK")
            conn.cancel()
            return
        }
        conn.start(queue: netQueue)
        var finished = false
        let timeoutWork = DispatchWorkItem { [weak self] in
            guard !finished else { return }
            finished = true
            self?.sendResponse(
                conn: conn,
                status: "408 Request Timeout",
                contentType: "application/json",
                body: Data("{\"ok\":false,\"error\":\"read_timeout\"}".utf8)
            )
        }
        netQueue.asyncAfter(deadline: .now() + Self.readTimeoutSec, execute: timeoutWork)
        receiveRequest(conn: conn, buffer: Data(), timeoutWork: timeoutWork) {
            finished = true
            timeoutWork.cancel()
        }
    }

    private func receiveRequest(
        conn: NWConnection,
        buffer: Data,
        timeoutWork: DispatchWorkItem,
        markFinished: @escaping () -> Void
    ) {
        conn.receive(minimumIncompleteLength: 1, maximumLength: 65536) { [weak self] data, _, isComplete, error in
            guard let self = self else {
                markFinished()
                conn.cancel()
                return
            }
            if timeoutWork.isCancelled {
                return
            }
            if error != nil {
                markFinished()
                conn.cancel()
                return
            }
            var acc = buffer
            if let chunk = data {
                if acc.count + chunk.count > Self.maxHeaderBytes + Self.maxBodyBytes + 4 {
                    markFinished()
                    self.sendResponse(
                        conn: conn,
                        status: "413 Payload Too Large",
                        contentType: "application/json",
                        body: Data("{\"ok\":false,\"error\":\"payload_too_large\"}".utf8)
                    )
                    return
                }
                acc.append(chunk)
            }

            switch Self.tryParseHttpRequest(acc) {
            case .parsed(let parsed):
                markFinished()
                self.dispatchRequest(parsed, conn: conn)
                return
            case .badRequest(let err):
                markFinished()
                self.sendResponse(
                    conn: conn,
                    status: "400 Bad Request",
                    contentType: "application/json",
                    body: Data("{\"ok\":false,\"error\":\"\(err)\"}".utf8)
                )
                return
            case .payloadTooLarge:
                markFinished()
                self.sendResponse(
                    conn: conn,
                    status: "413 Payload Too Large",
                    contentType: "application/json",
                    body: Data("{\"ok\":false,\"error\":\"payload_too_large\"}".utf8)
                )
                return
            case .incomplete:
                if isComplete {
                    markFinished()
                    self.sendResponse(
                        conn: conn,
                        status: "400 Bad Request",
                        contentType: "application/json",
                        body: Data("{\"ok\":false,\"error\":\"malformed_http\"}".utf8)
                    )
                    return
                }
                self.receiveRequest(conn: conn, buffer: acc, timeoutWork: timeoutWork, markFinished: markFinished)
            }
        }
    }

    private struct HttpRequest {
        let method: String
        let path: String
        let body: Data
    }

    private enum HttpParseResult {
        case incomplete
        case parsed(HttpRequest)
        case badRequest(String)
        case payloadTooLarge
    }

    private static func tryParseHttpRequest(_ data: Data) -> HttpParseResult {
        let separator = Data("\r\n\r\n".utf8)
        guard let headerEnd = data.range(of: separator) else {
            if data.count > maxHeaderBytes {
                return .badRequest("headers_too_large")
            }
            return .incomplete
        }
        if headerEnd.lowerBound > maxHeaderBytes {
            return .badRequest("headers_too_large")
        }
        guard let headerStr = String(data: data[..<headerEnd.lowerBound], encoding: .utf8) else {
            return .badRequest("invalid_utf8_headers")
        }
        let lines = headerStr.components(separatedBy: "\r\n")
        guard let requestLine = lines.first else {
            return .badRequest("empty_request_line")
        }
        let parts = requestLine.split(separator: " ")
        guard parts.count >= 2 else {
            return .badRequest("malformed_request_line")
        }

        var parsedContentLength: Int? = nil
        for line in lines.dropFirst() {
            if let colon = line.firstIndex(of: ":") {
                let key = line[..<colon].trimmingCharacters(in: .whitespaces).lowercased()
                let val = line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
                if key == "transfer-encoding" {
                    return .badRequest("unsupported_transfer_encoding")
                }
                if key == "content-length" {
                    guard !val.isEmpty, val.utf8.allSatisfy({ $0 >= 48 && $0 <= 57 }) else {
                        return .badRequest("invalid_content_length")
                    }
                    guard let cl = Int(val), cl <= maxBodyBytes else {
                        return .payloadTooLarge
                    }
                    if let prev = parsedContentLength, prev != cl {
                        return .badRequest("conflicting_content_length")
                    }
                    parsedContentLength = cl
                }
            }
        }

        let contentLength = parsedContentLength ?? 0
        let bodyStart = headerEnd.upperBound
        let neededTotal = bodyStart + contentLength
        if data.count < neededTotal {
            return .incomplete
        }
        let body = data[bodyStart..<neededTotal]
        return .parsed(HttpRequest(method: String(parts[0]), path: String(parts[1]), body: Data(body)))
    }

    private func dispatchRequest(_ req: HttpRequest, conn: NWConnection) {
        let cleanPath = req.path.split(separator: "?").first.map(String.init) ?? req.path
        DispatchQueue.main.async { [weak self] in
            guard let self = self else {
                conn.cancel()
                return
            }
            let (status, contentType, body) = self.executeOnMain(method: req.method, path: cleanPath, body: req.body)
            self.sendResponse(conn: conn, status: status, contentType: contentType, body: body)
        }
    }

    private func screenMetrics() -> (widthPt: Double, heightPt: Double, scale: Double) {
        let sb = XCUIApplication(bundleIdentifier: "com.apple.springboard")
        let frame = sb.frame
        let scale = Double(UIScreen.main.scale)
        let w = frame.size.width > 0 ? Double(frame.size.width) : Double(UIScreen.main.bounds.size.width)
        let h = frame.size.height > 0 ? Double(frame.size.height) : Double(UIScreen.main.bounds.size.height)
        return (w, h, scale > 0 ? scale : 1.0)
    }

    private func mapToPoints(x: Double, y: Double, frameWidth: Double?, frameHeight: Double?) -> CGVector {
        let m = screenMetrics()
        if let fw = frameWidth, let fh = frameHeight, fw > 0, fh > 0 {
            let px = max(0.0, min(m.widthPt - 1.0, (x / fw) * m.widthPt))
            let py = max(0.0, min(m.heightPt - 1.0, (y / fh) * m.heightPt))
            return CGVector(dx: px, dy: py)
        }
        return CGVector(
            dx: max(0.0, min(m.widthPt - 1.0, x)),
            dy: max(0.0, min(m.heightPt - 1.0, y))
        )
    }

    private func executeOnMain(method: String, path: String, body: Data) -> (String, String, Data) {
        switch (method, path) {
        case ("GET", "/health"):
            let m = screenMetrics()
            let payload: [String: Any] = [
                "ok": true,
                "runner": "mgo-ios-xcuitest",
                "version": "0.1.0",
                "screen_points": ["width": Int(m.widthPt.rounded()), "height": Int(m.heightPt.rounded())],
                "screen_pixels": ["width": Int((m.widthPt * m.scale).rounded()), "height": Int((m.heightPt * m.scale).rounded())],
                "scale": m.scale,
                "active_bundle_id": activeBundleId,
            ]
            return jsonResponse(status: "200 OK", object: payload)

        case ("GET", "/screenshot"):
            let png = XCUIScreen.main.screenshot().pngRepresentation
            return ("200 OK", "image/png", png)

        case ("GET", "/tree"):
            let m = screenMetrics()
            let app = XCUIApplication(bundleIdentifier: activeBundleId)
            var nodes: [UiNodePayload] = []
            if let root = try? app.snapshot() {
                Self.collectNodes(snapshot: root, scale: m.scale, depth: 0, out: &nodes)
            }
            let resp = TreeResponse(
                screen_points: ["width": m.widthPt, "height": m.heightPt],
                scale: m.scale,
                nodes: nodes
            )
            let data = (try? JSONEncoder().encode(resp)) ?? Data("{\"nodes\":[]}".utf8)
            return ("200 OK", "application/json", data)

        case ("POST", "/tap"):
            guard let req = try? JSONDecoder().decode(TapRequest.self, from: body) else {
                return jsonResponse(status: "400 Bad Request", object: ["ok": false, "error": "invalid_tap_json"])
            }
            let pt = mapToPoints(x: req.x, y: req.y, frameWidth: req.frame_width, frameHeight: req.frame_height)
            let sb = XCUIApplication(bundleIdentifier: "com.apple.springboard")
            let origin = sb.coordinate(withNormalizedOffset: CGVector(dx: 0, dy: 0))
            origin.withOffset(pt).tap()
            return jsonResponse(status: "200 OK", object: ["ok": true, "action": "tap", "pt_x": pt.dx, "pt_y": pt.dy])

        case ("POST", "/swipe"):
            guard let req = try? JSONDecoder().decode(SwipeRequest.self, from: body) else {
                return jsonResponse(status: "400 Bad Request", object: ["ok": false, "error": "invalid_swipe_json"])
            }
            let p1 = mapToPoints(x: req.x1, y: req.y1, frameWidth: req.frame_width, frameHeight: req.frame_height)
            let p2 = mapToPoints(x: req.x2, y: req.y2, frameWidth: req.frame_width, frameHeight: req.frame_height)
            let sb = XCUIApplication(bundleIdentifier: "com.apple.springboard")
            let origin = sb.coordinate(withNormalizedOffset: CGVector(dx: 0, dy: 0))
            let start = origin.withOffset(p1)
            let end = origin.withOffset(p2)
            let dist = hypot(p2.dx - p1.dx, p2.dy - p1.dy)
            let durSec = max(0.05, min(3.0, (req.duration_ms ?? 300.0) / 1000.0))
            let velocity = XCUIGestureVelocity(max(50.0, dist / durSec))
            start.press(forDuration: 0.02, thenDragTo: end, withVelocity: velocity, thenHoldForDuration: 0.0)
            return jsonResponse(status: "200 OK", object: ["ok": true, "action": "swipe"])

        case ("POST", "/key"):
            guard let req = try? JSONDecoder().decode(KeyRequest.self, from: body) else {
                return jsonResponse(status: "400 Bad Request", object: ["ok": false, "error": "invalid_key_json"])
            }
            switch req.key.lowercased() {
            case "home":
                XCUIDevice.shared.press(.home)
                activeBundleId = "com.apple.springboard"
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "home"])
            case "volume_up":
                XCUIDevice.shared.press(.volumeUp)
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "volume_up"])
            case "volume_down":
                XCUIDevice.shared.press(.volumeDown)
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "volume_down"])
            case "back":
                let m = screenMetrics()
                let sb = XCUIApplication(bundleIdentifier: "com.apple.springboard")
                let origin = sb.coordinate(withNormalizedOffset: CGVector(dx: 0, dy: 0))
                let start = origin.withOffset(CGVector(dx: 6.0, dy: m.heightPt * 0.5))
                let end = origin.withOffset(CGVector(dx: m.widthPt * 0.65, dy: m.heightPt * 0.5))
                start.press(forDuration: 0.02, thenDragTo: end, withVelocity: .default, thenHoldForDuration: 0.0)
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "back"])
            default:
                return jsonResponse(status: "400 Bad Request", object: ["ok": false, "error": "unsupported_key"])
            }

        case ("POST", "/text"):
            guard let req = try? JSONDecoder().decode(TextRequest.self, from: body) else {
                return jsonResponse(status: "400 Bad Request", object: ["ok": false, "error": "invalid_text_json"])
            }
            let app = XCUIApplication(bundleIdentifier: activeBundleId)
            app.typeText(req.text)
            return jsonResponse(status: "200 OK", object: ["ok": true, "action": "text"])

        case ("POST", "/launch"):
            guard let req = try? JSONDecoder().decode(LaunchRequest.self, from: body) else {
                return jsonResponse(status: "400 Bad Request", object: ["ok": false, "error": "invalid_launch_json"])
            }
            guard Self.isValidBundleId(req.bundle_id) else {
                return jsonResponse(status: "400 Bad Request", object: ["ok": false, "error": "invalid_bundle_id"])
            }
            let app = XCUIApplication(bundleIdentifier: req.bundle_id)
            app.activate()
            activeBundleId = req.bundle_id
            return jsonResponse(status: "200 OK", object: ["ok": true, "action": "launch", "bundle_id": req.bundle_id])

        case ("POST", "/shutdown"):
            keepRunning = false
            return jsonResponse(status: "200 OK", object: ["ok": true, "action": "shutdown"])

        default:
            return jsonResponse(status: "404 Not Found", object: ["ok": false, "error": "not_found"])
        }
    }

    private static func isValidBundleId(_ id: String) -> Bool {
        guard !id.isEmpty, id.count <= 160, !id.hasPrefix("-"), !id.hasPrefix("."), !id.hasSuffix("."), !id.contains("..") else {
            return false
        }
        return id.utf8.allSatisfy { b in
            (b >= 48 && b <= 57) || (b >= 65 && b <= 90) || (b >= 97 && b <= 122) || b == 46 || b == 45 || b == 95
        }
    }

    private static func collectNodes(snapshot: XCUIElementSnapshot, scale: Double, depth: Int, out: inout [UiNodePayload]) {
        if depth > 10 || out.count >= 200 {
            return
        }
        let f = snapshot.frame
        let text = !snapshot.label.isEmpty ? snapshot.label : snapshot.title
        let ident = snapshot.identifier
        let clickable = snapshot.isEnabled && (
            snapshot.elementType == .button ||
            snapshot.elementType == .icon ||
            snapshot.elementType == .cell ||
            snapshot.elementType == .link ||
            snapshot.elementType == .textField ||
            snapshot.elementType == .searchField ||
            snapshot.elementType == .switch ||
            snapshot.elementType == .tab
        )
        if !text.isEmpty || !ident.isEmpty || clickable {
            let x1 = Int((Double(f.origin.x) * scale).rounded())
            let y1 = Int((Double(f.origin.y) * scale).rounded())
            let x2 = Int((Double(f.origin.x + f.size.width) * scale).rounded())
            let y2 = Int((Double(f.origin.y + f.size.height) * scale).rounded())
            out.append(UiNodePayload(
                id: ident.isEmpty ? "ax-\(out.count)" : ident,
                text: text,
                class_name: "XCUIElementType(\(snapshot.elementType.rawValue))",
                bounds: [x1, y1, x2, y2],
                clickable: clickable
            ))
        }
        for child in snapshot.children {
            if out.count >= 200 { break }
            collectNodes(snapshot: child, scale: scale, depth: depth + 1, out: &out)
        }
    }

    private func jsonResponse(status: String, object: [String: Any]) -> (String, String, Data) {
        let data = (try? JSONSerialization.data(withJSONObject: object)) ?? Data("{\"ok\":false}".utf8)
        return (status, "application/json", data)
    }

    private func sendResponse(conn: NWConnection, status: String, contentType: String, body: Data) {
        let header = "HTTP/1.1 \(status)\r\nContent-Type: \(contentType)\r\nContent-Length: \(body.count)\r\nConnection: close\r\n\r\n"
        var resp = Data(header.utf8)
        resp.append(body)
        conn.send(content: resp, completion: .contentProcessed { _ in
            conn.cancel()
        })
    }
}
