// Clean-room MIT/Apache-2.0 Apple XCUITest device-level control runner for mgo.
// Zero third-party dependencies: uses only Apple XCTest, UIKit, Foundation, and Network.framework.
import Foundation
import Network
import ObjectiveC.runtime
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
    let interactive: Bool?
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
    private var springboard: XCUIApplication?
    private var springboardOrigin: XCUICoordinate?
    private var cachedPortraitWidthPt: Double = 390.0
    private var cachedPortraitHeightPt: Double = 844.0
    private var cachedScale: Double = 3.0
    private var usedGenericFallbackMetrics: Bool = false
    private var cachedDeviceOrientation: UIDeviceOrientation = .portrait
    private var orientationObserver: NSObjectProtocol?
    private let issueLock = NSLock()
    private var servingRequests: Bool = false
    private var inFlightRequest: Bool = false
    private var lastRequestIssue: String? = nil

    private static let maxHeaderBytes = 16 * 1024
    private static let maxBodyBytes = 1_048_576
    private static let readTimeoutSec: TimeInterval = 5.0
    private static let keepAliveIdleTimeoutSec: TimeInterval = 60.0

    override func setUp() {
        super.setUp()
        continueAfterFailure = true
    }

    override func record(_ issue: XCTIssue) {
        let desc = issue.compactDescription
        issueLock.lock()
        let isServing = servingRequests
        if isServing && inFlightRequest {
            if let existing = lastRequestIssue {
                lastRequestIssue = "\(existing); \(desc)"
            } else {
                lastRequestIssue = desc
            }
        }
        issueLock.unlock()
        if isServing {
            NSLog("MGO_IOS_RUNNER_XCTISSUE: %@", desc)
            return
        }
        super.record(issue)
    }

    private func fallbackSpringboardOrigin() -> XCUICoordinate {
        if let origin = self.springboardOrigin {
            return origin
        }
        let sb = self.springboard ?? XCUIApplication(bundleIdentifier: "com.apple.springboard")
        self.springboard = sb
        let origin = sb.coordinate(withNormalizedOffset: CGVector(dx: 0, dy: 0))
        self.springboardOrigin = origin
        return origin
    }

    func testRunMgoControlServer() throws {
        // Compute true full-screen hardware logical portrait points with ZERO XCTest AX IPC at startup.
        // Calling `XCUIApplication("com.apple.springboard").frame` at startup can stall for 60s+
        // on SpringBoard AX quiescence (e.g. while locked or during CoreMediaIO capture) before
        // `NWListener` even binds port 8187!
        // Note: Apple's `XCTRunner.app` omits `UILaunchScreen`, which can cause `UIScreen.main`
        // inside a UI test process to report legacy iPhone 4S `320x480pt` compatibility bounds
        // (`960x1440px` @3x). `resolveNativePortraitScreenMetrics()` never falls back to `320x480`
        // on modern iOS devices.
        let resolved = resolveNativePortraitScreenMetrics()
        self.cachedPortraitWidthPt = resolved.widthPt
        self.cachedPortraitHeightPt = resolved.heightPt
        self.cachedScale = resolved.scale
        self.usedGenericFallbackMetrics = resolved.usedFallback

        // Track orientation passively via UIKit notification + UIScreen.main.bounds geometry
        // so `/health` and input requests perform ZERO XCTest AX IPCs.
        UIDevice.current.beginGeneratingDeviceOrientationNotifications()
        let initialOrient = UIDevice.current.orientation
        if initialOrient.isPortrait || initialOrient.isLandscape {
            self.cachedDeviceOrientation = initialOrient
        } else {
            let boundsSize = UIScreen.main.bounds.size
            self.cachedDeviceOrientation = boundsSize.width > boundsSize.height ? .landscapeLeft : .portrait
        }
        self.orientationObserver = NotificationCenter.default.addObserver(
            forName: UIDevice.orientationDidChangeNotification,
            object: nil,
            queue: .main
        ) { [weak self] _ in
            let orient = UIDevice.current.orientation
            if orient.isPortrait || orient.isLandscape {
                self?.cachedDeviceOrientation = orient
            }
        }

        let portNum: UInt16 = UInt16(ProcessInfo.processInfo.environment["MGO_RUNNER_PORT"] ?? "") ?? 8187
        guard let port = NWEndpoint.Port(rawValue: portNum) else {
            XCTFail("Invalid MGO_RUNNER_PORT")
            return
        }

        // Bind strictly to device loopback (127.0.0.1) so Wi-Fi/LAN peers can never reach the runner.
        // macOS connects over USB via /var/run/usbmuxd, which forwards directly to device loopback.
        let params = NWParameters.tcp
        params.allowLocalEndpointReuse = true
        if let tcp = params.defaultProtocolStack.transportProtocol as? NWProtocolTCP.Options {
            tcp.noDelay = true
        }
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
        issueLock.lock()
        servingRequests = true
        inFlightRequest = false
        lastRequestIssue = nil
        issueLock.unlock()
        while keepRunning {
            autoreleasepool {
                RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: 0.01))
            }
        }
        issueLock.lock()
        servingRequests = false
        inFlightRequest = false
        lastRequestIssue = nil
        issueLock.unlock()
        if let obs = self.orientationObserver {
            NotificationCenter.default.removeObserver(obs)
            self.orientationObserver = nil
        }
        UIDevice.current.endGeneratingDeviceOrientationNotifications()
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
        beginNextRequest(conn: conn, buffer: Data(), isReused: false)
    }

    /// Per-request read & timeout state confined strictly to the serial `netQueue`.
    private final class RequestReadState {
        var finished = false
        var waitingIdleKeepAlive: Bool
        var activeTimer: DispatchWorkItem?

        init(waitingIdleKeepAlive: Bool) {
            self.waitingIdleKeepAlive = waitingIdleKeepAlive
        }

        func cancelTimer() {
            activeTimer?.cancel()
            activeTimer = nil
        }

        func finish() {
            finished = true
            cancelTimer()
        }
    }

    private func armTimeout(conn: NWConnection, state: RequestReadState, timeoutSec: TimeInterval, isIdle: Bool) {
        state.cancelTimer()
        let work = DispatchWorkItem { [weak self, weak state] in
            guard let state = state, !state.finished else { return }
            state.finish()
            if isIdle {
                conn.cancel()
            } else {
                self?.sendResponse(
                    conn: conn,
                    status: "408 Request Timeout",
                    contentType: "application/json",
                    body: Data("{\"ok\":false,\"error\":\"read_timeout\"}".utf8),
                    keepAlive: false,
                    leftover: Data()
                )
            }
        }
        state.activeTimer = work
        netQueue.asyncAfter(deadline: .now() + timeoutSec, execute: work)
    }

    private func beginNextRequest(conn: NWConnection, buffer: Data, isReused: Bool) {
        // If leftover bytes already contain a complete pipelined HTTP request, dispatch immediately.
        if !buffer.isEmpty {
            switch Self.tryParseHttpRequest(buffer) {
            case .parsed(let parsed, let leftover):
                dispatchRequest(parsed, conn: conn, leftover: leftover)
                return
            case .badRequest(let err):
                sendResponse(
                    conn: conn,
                    status: "400 Bad Request",
                    contentType: "application/json",
                    body: Data("{\"ok\":false,\"error\":\"\(err)\"}".utf8),
                    keepAlive: false,
                    leftover: Data()
                )
                return
            case .payloadTooLarge:
                sendResponse(
                    conn: conn,
                    status: "413 Payload Too Large",
                    contentType: "application/json",
                    body: Data("{\"ok\":false,\"error\":\"payload_too_large\"}".utf8),
                    keepAlive: false,
                    leftover: Data()
                )
                return
            case .incomplete:
                break
            }
        }

        // Only use the 60s idle keep-alive timer while 0 bytes of the next request have arrived.
        // As soon as the first byte arrives (or if partial pipelined bytes already exist), enforce
        // the strict 5s `readTimeoutSec` request timer.
        let isIdleKeepAlive = isReused && buffer.isEmpty
        let state = RequestReadState(waitingIdleKeepAlive: isIdleKeepAlive)
        let timeoutSec = isIdleKeepAlive ? Self.keepAliveIdleTimeoutSec : Self.readTimeoutSec
        armTimeout(conn: conn, state: state, timeoutSec: timeoutSec, isIdle: isIdleKeepAlive)
        receiveRequest(conn: conn, buffer: buffer, state: state)
    }

    private func receiveRequest(
        conn: NWConnection,
        buffer: Data,
        state: RequestReadState
    ) {
        conn.receive(minimumIncompleteLength: 1, maximumLength: 65536) { [weak self] data, _, isComplete, error in
            guard let self = self else {
                state.finish()
                conn.cancel()
                return
            }
            // Checked strictly on serial `netQueue`: if the timeout timer already fired, ignore
            // any already-enqueued `conn.receive` callback so we never dispatch twice.
            guard !state.finished else {
                return
            }
            if error != nil {
                state.finish()
                conn.cancel()
                return
            }
            var acc = buffer
            if let chunk = data, !chunk.isEmpty {
                if state.waitingIdleKeepAlive {
                    // First byte of the next request arrived on a reused keep-alive connection:
                    // cancel the 60s idle timer and switch to the 5s per-request read timeout.
                    state.waitingIdleKeepAlive = false
                    self.armTimeout(conn: conn, state: state, timeoutSec: Self.readTimeoutSec, isIdle: false)
                }
                if acc.count + chunk.count > Self.maxHeaderBytes + Self.maxBodyBytes + 4 {
                    state.finish()
                    self.sendResponse(
                        conn: conn,
                        status: "413 Payload Too Large",
                        contentType: "application/json",
                        body: Data("{\"ok\":false,\"error\":\"payload_too_large\"}".utf8),
                        keepAlive: false,
                        leftover: Data()
                    )
                    return
                }
                acc.append(chunk)
            }

            if acc.isEmpty && isComplete {
                // Clean peer EOF between keep-alive requests.
                state.finish()
                conn.cancel()
                return
            }

            switch Self.tryParseHttpRequest(acc) {
            case .parsed(let parsed, let leftover):
                state.finish()
                self.dispatchRequest(parsed, conn: conn, leftover: leftover)
                return
            case .badRequest(let err):
                state.finish()
                self.sendResponse(
                    conn: conn,
                    status: "400 Bad Request",
                    contentType: "application/json",
                    body: Data("{\"ok\":false,\"error\":\"\(err)\"}".utf8),
                    keepAlive: false,
                    leftover: Data()
                )
                return
            case .payloadTooLarge:
                state.finish()
                self.sendResponse(
                    conn: conn,
                    status: "413 Payload Too Large",
                    contentType: "application/json",
                    body: Data("{\"ok\":false,\"error\":\"payload_too_large\"}".utf8),
                    keepAlive: false,
                    leftover: Data()
                )
                return
            case .incomplete:
                if isComplete {
                    state.finish()
                    if state.waitingIdleKeepAlive && acc.isEmpty {
                        conn.cancel()
                    } else {
                        self.sendResponse(
                            conn: conn,
                            status: "400 Bad Request",
                            contentType: "application/json",
                            body: Data("{\"ok\":false,\"error\":\"malformed_http\"}".utf8),
                            keepAlive: false,
                            leftover: Data()
                        )
                    }
                    return
                }
                self.receiveRequest(conn: conn, buffer: acc, state: state)
            }
        }
    }

    private struct HttpRequest {
        let method: String
        let path: String
        let body: Data
        let keepAlive: Bool
    }

    private enum HttpParseResult {
        case incomplete
        case parsed(HttpRequest, Data)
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
        let httpVersion = parts.count >= 3 ? String(parts[2]).uppercased() : "HTTP/1.1"
        var keepAlive = httpVersion != "HTTP/1.0"

        var parsedContentLength: Int? = nil
        for line in lines.dropFirst() {
            if let colon = line.firstIndex(of: ":") {
                let key = line[..<colon].trimmingCharacters(in: .whitespaces).lowercased()
                let val = line[line.index(after: colon)...].trimmingCharacters(in: .whitespaces)
                if key == "transfer-encoding" {
                    return .badRequest("unsupported_transfer_encoding")
                }
                if key == "connection" {
                    let lower = val.lowercased()
                    if lower.contains("close") {
                        keepAlive = false
                    } else if lower.contains("keep-alive") {
                        keepAlive = true
                    }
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
        let leftover = data.count > neededTotal ? Data(data[neededTotal...]) : Data()
        return .parsed(
            HttpRequest(
                method: String(parts[0]),
                path: String(parts[1]),
                body: Data(body),
                keepAlive: keepAlive
            ),
            leftover
        )
    }

    private func dispatchRequest(_ req: HttpRequest, conn: NWConnection, leftover: Data) {
        let cleanPath = req.path.split(separator: "?").first.map(String.init) ?? req.path
        DispatchQueue.main.async { [weak self] in
            guard let self = self else {
                conn.cancel()
                return
            }
            let (status, contentType, body) = self.executeOnMain(method: req.method, path: cleanPath, body: req.body)
            let shouldKeepAlive = req.keepAlive && self.keepRunning && cleanPath != "/shutdown"
            self.sendResponse(
                conn: conn,
                status: status,
                contentType: contentType,
                body: body,
                keepAlive: shouldKeepAlive,
                leftover: leftover
            )
        }
    }

    /// Returns `true` when logical point dimensions match iOS's legacy 3.5-inch iPhone 4S
    /// `320x480pt` compatibility viewport (which `XCTRunner.app` triggers when lacking `UILaunchScreen`).
    private static func isLegacyCompatibilityViewport(widthPt: Double, heightPt: Double) -> Bool {
        let minSide = min(widthPt, heightPt)
        let maxSide = max(widthPt, heightPt)
        return minSide <= 320.5 && maxSide <= 480.5
    }

    /// Maps Apple hardware `ProductType` (from POSIX `uname`, zero AX IPC) to exact native
    /// portrait logical points `(widthPt, heightPt)` and UIKit Retina `scale`.
    private static func hardwareDisplayMetrics(for productType: String?) -> (widthPt: Double, heightPt: Double, scale: Double)? {
        guard let pt = productType?.trimmingCharacters(in: .whitespacesAndNewlines), !pt.isEmpty else {
            return nil
        }
        switch pt {
        // iPhone 5 / 5s / SE 1st gen (320x568pt @2x)
        case "iPhone5,1", "iPhone5,2", "iPhone5,3", "iPhone5,4", "iPhone6,1", "iPhone6,2", "iPhone8,4":
            return (320.0, 568.0, 2.0)
        // iPhone 6 / 6s / 7 / 8 / SE 2nd gen / SE 3rd gen (375x667pt @2x = 750x1334px)
        case "iPhone7,2", "iPhone8,1", "iPhone9,1", "iPhone9,3", "iPhone10,1", "iPhone10,4", "iPhone12,8", "iPhone14,6":
            return (375.0, 667.0, 2.0)
        // iPhone 6 Plus / 6s Plus / 7 Plus / 8 Plus (414x736pt logical, 1080x1920 physical @~2.6087x downsampled)
        case "iPhone7,1", "iPhone8,2", "iPhone9,2", "iPhone9,4", "iPhone10,2", "iPhone10,5":
            return (414.0, 736.0, 1080.0 / 414.0)
        // iPhone X / XS / 11 Pro / 12 mini / 13 mini (375x812pt @3x)
        case "iPhone10,3", "iPhone10,6", "iPhone11,2", "iPhone12,3", "iPhone13,1", "iPhone14,4":
            return (375.0, 812.0, 3.0)
        // iPhone XR / 11 (414x896pt @2x = 828x1792px)
        case "iPhone11,8", "iPhone12,1":
            return (414.0, 896.0, 2.0)
        // iPhone XS Max / 11 Pro Max (414x896pt @3x = 1242x2688px)
        case "iPhone11,4", "iPhone11,6", "iPhone12,5":
            return (414.0, 896.0, 3.0)
        // iPhone 12 / 12 Pro / 13 / 13 Pro / 14 / 16e (390x844pt @3x = 1170x2532px)
        case "iPhone13,2", "iPhone13,3", "iPhone14,2", "iPhone14,5", "iPhone14,7", "iPhone17,5":
            return (390.0, 844.0, 3.0)
        // iPhone 12 Pro Max / 13 Pro Max / 14 Plus (428x926pt @3x = 1284x2778px)
        case "iPhone13,4", "iPhone14,3", "iPhone14,8":
            return (428.0, 926.0, 3.0)
        // iPhone 14 Pro / 15 / 15 Pro / 16 (393x852pt @3x = 1179x2556px)
        case "iPhone15,2", "iPhone15,4", "iPhone16,1", "iPhone17,3":
            return (393.0, 852.0, 3.0)
        // iPhone 14 Pro Max / 15 Plus / 15 Pro Max / 16 Plus (430x932pt @3x = 1290x2796px)
        case "iPhone15,3", "iPhone15,5", "iPhone16,2", "iPhone17,4":
            return (430.0, 932.0, 3.0)
        // iPhone 16 Pro / 17 / 17 Pro (402x874pt @3x = 1206x2622px)
        case "iPhone17,1", "iPhone18,1", "iPhone18,3":
            return (402.0, 874.0, 3.0)
        // iPhone 16 Pro Max / 17 Pro Max (440x956pt @3x = 1320x2868px)
        case "iPhone17,2", "iPhone18,2":
            return (440.0, 956.0, 3.0)
        // iPhone Air (420x912pt @3x = 1260x2736px)
        case "iPhone18,4":
            return (420.0, 912.0, 3.0)
        default:
            return nil
        }
    }

    /// Resolves true full-screen native portrait logical points and scale purely in-process (0ms,
    /// zero AX IPC), never falling back to legacy `320x480pt` compatibility dimensions.
    private func resolveNativePortraitScreenMetrics() -> (widthPt: Double, heightPt: Double, scale: Double, usedFallback: Bool) {
        let nativeScale = Double(UIScreen.main.nativeScale)
        let scale = nativeScale > 0 ? nativeScale : max(1.0, Double(UIScreen.main.scale))

        let nativeSize = UIScreen.main.nativeBounds.size
        if nativeSize.width > 0 && nativeSize.height > 0 {
            let pw = Double(min(nativeSize.width, nativeSize.height)) / scale
            let ph = Double(max(nativeSize.width, nativeSize.height)) / scale
            if !Self.isLegacyCompatibilityViewport(widthPt: pw, heightPt: ph) {
                return (pw, ph, scale, false)
            }
        }

        let boundsSize = UIScreen.main.bounds.size
        if boundsSize.width > 0 && boundsSize.height > 0 {
            let bw = Double(min(boundsSize.width, boundsSize.height))
            let bh = Double(max(boundsSize.width, boundsSize.height))
            if !Self.isLegacyCompatibilityViewport(widthPt: bw, heightPt: bh) {
                return (bw, bh, scale, false)
            }
        }

        // Check physical display modes (`preferredMode` / `availableModes`) when UIKit is in
        // 320x480 compatibility mode.
        var bestModeW = 0.0
        var bestModeH = 0.0
        var modes = UIScreen.main.availableModes
        if let preferred = UIScreen.main.preferredMode {
            modes.append(preferred)
        }
        for mode in modes {
            let mw = Double(min(mode.size.width, mode.size.height))
            let mh = Double(max(mode.size.width, mode.size.height))
            if mw * mh > bestModeW * bestModeH {
                bestModeW = mw
                bestModeH = mh
            }
        }
        if bestModeW > 0 && bestModeH > 0 {
            let pw = bestModeW / scale
            let ph = bestModeH / scale
            if !Self.isLegacyCompatibilityViewport(widthPt: pw, heightPt: ph) {
                return (pw, ph, scale, false)
            }
        }

        // Hardware ProductType (`uname`) is never virtualized by UIKit compatibility mode.
        if let hw = Self.hardwareDisplayMetrics(for: Self.hardwareProductType()) {
            return (hw.widthPt, hw.heightPt, hw.scale, false)
        }

        // Modern iOS 16+ minimum deployment target has no 320x480 hardware; default to 390x844pt.
        return (390.0, 844.0, scale, true)
    }

    /// Zero-AX orientation check using `UIScreen.main.bounds` geometry and passive cached
    /// `UIDevice.orientationDidChangeNotification` state (zero `XCUIDevice.shared.orientation` AX IPC).
    private func zeroAxIsLandscape() -> Bool {
        let bounds = UIScreen.main.bounds.size
        if bounds.width > 0 && bounds.height > 0 && bounds.width != bounds.height {
            if bounds.width > bounds.height {
                return true
            }
            if cachedDeviceOrientation.isLandscape {
                return true
            }
            return false
        }
        return cachedDeviceOrientation.isLandscape
    }

    /// Zero-AX geometry for `/health` polls: derives portrait/landscape from `UIScreen.main.bounds`
    /// and passive cached orientation state without triggering XCTest AX queries.
    private func healthScreenMetrics() -> (widthPt: Double, heightPt: Double, scale: Double, isLandscape: Bool) {
        let isLandscape = zeroAxIsLandscape()
        let scale = cachedScale > 0 ? cachedScale : max(1.0, Double(UIScreen.main.nativeScale > 0 ? UIScreen.main.nativeScale : UIScreen.main.scale))
        let basePortraitW = cachedPortraitWidthPt > 0 ? cachedPortraitWidthPt : 390.0
        let basePortraitH = cachedPortraitHeightPt > 0 ? cachedPortraitHeightPt : 844.0
        let w = isLandscape ? basePortraitH : basePortraitW
        let h = isLandscape ? basePortraitW : basePortraitH
        return (w, h, scale, isLandscape)
    }

    private func screenMetrics(frameWidth: Double? = nil, frameHeight: Double? = nil) -> (widthPt: Double, heightPt: Double, scale: Double) {
        // Instant 0.001ms in-memory lookup using true logical portrait dimensions cached once at startup
        // and zero-AX orientation geometry (never invokes `XCUIDevice.shared.orientation`).
        var portraitW = cachedPortraitWidthPt
        var portraitH = cachedPortraitHeightPt
        let isLandscape: Bool
        if let fw = frameWidth, let fh = frameHeight, fw > 0, fh > 0 {
            isLandscape = fw > fh
            if usedGenericFallbackMetrics && cachedScale > 0 {
                let candidateW = min(fw, fh) / cachedScale
                let candidateH = max(fw, fh) / cachedScale
                if !Self.isLegacyCompatibilityViewport(widthPt: candidateW, heightPt: candidateH) {
                    portraitW = candidateW
                    portraitH = candidateH
                }
            }
        } else {
            isLandscape = zeroAxIsLandscape()
        }
        let w = isLandscape ? portraitH : portraitW
        let h = isLandscape ? portraitW : portraitH
        return (w, h, cachedScale)
    }

    private func currentInterfaceOrientation(frameWidth: Double?, frameHeight: Double?) -> Int {
        if let fw = frameWidth, let fh = frameHeight, fw > 0, fh > 0 {
            if fw > fh {
                return cachedDeviceOrientation == .landscapeRight
                    ? UIInterfaceOrientation.landscapeLeft.rawValue
                    : UIInterfaceOrientation.landscapeRight.rawValue
            }
            return cachedDeviceOrientation == .portraitUpsideDown
                ? UIInterfaceOrientation.portraitUpsideDown.rawValue
                : UIInterfaceOrientation.portrait.rawValue
        }
        switch cachedDeviceOrientation {
        case .portraitUpsideDown:
            return UIInterfaceOrientation.portraitUpsideDown.rawValue
        case .landscapeLeft:
            return UIInterfaceOrientation.landscapeRight.rawValue
        case .landscapeRight:
            return UIInterfaceOrientation.landscapeLeft.rawValue
        case .portrait:
            return UIInterfaceOrientation.portrait.rawValue
        default:
            return zeroAxIsLandscape()
                ? UIInterfaceOrientation.landscapeRight.rawValue
                : UIInterfaceOrientation.portrait.rawValue
        }
    }

    /// Fast non-quiescence touch synthesis via XCTest's on-device `XCUIDevice.eventSynthesizer`
    /// (`XCSynthesizedEventRecord` + `XCPointerEventPath`), completely bypassing the 800-1300ms
    /// `Find the Application` + `Wait for com.apple.springboard to idle` AX quiescence stalls.
    /// Returns `true` if synthesized directly, or `false` to fall back cleanly to public `XCUICoordinate`.
    private func synthesizeFastTouchPath(
        name: String,
        start: CGPoint,
        end: CGPoint?,
        durationSec: Double,
        orientationRaw: Int,
        holdSec: Double = 0.0
    ) -> Bool {
        guard
            let recordCls = NSClassFromString("XCSynthesizedEventRecord") as? NSObject.Type,
            let pathCls = NSClassFromString("XCPointerEventPath") as? NSObject.Type
        else {
            return false
        }

        let synthSel = Selector(("eventSynthesizer"))
        guard XCUIDevice.shared.responds(to: synthSel),
              let synthObj = XCUIDevice.shared.perform(synthSel)?.takeUnretainedValue()
        else {
            return false
        }

        let allocSel = Selector(("alloc"))
        let initRecordSel = Selector(("initWithName:interfaceOrientation:"))
        let addPathSel = Selector(("addPointerEventPath:"))
        let initTouchSel = Selector(("initForTouchAtPoint:offset:"))
        let moveSel = Selector(("moveToPoint:atOffset:"))
        let liftSel = Selector(("liftUpAtOffset:"))
        let execSel = Selector(("synthesizeEvent:completion:"))

        guard
            let initRecordMethod = class_getInstanceMethod(recordCls, initRecordSel),
            let addPathMethod = class_getInstanceMethod(recordCls, addPathSel),
            let initTouchMethod = class_getInstanceMethod(pathCls, initTouchSel),
            let moveMethod = class_getInstanceMethod(pathCls, moveSel),
            let liftMethod = class_getInstanceMethod(pathCls, liftSel),
            let synthClass: AnyClass = object_getClass(synthObj),
            let execMethod = class_getInstanceMethod(synthClass, execSel)
        else {
            return false
        }

        typealias AllocFn = @convention(c) (AnyClass, Selector) -> Unmanaged<AnyObject>
        typealias InitRecordFn = @convention(c) (Unmanaged<AnyObject>, Selector, NSString, Int) -> Unmanaged<AnyObject>?
        typealias AddPathFn = @convention(c) (AnyObject, Selector, AnyObject) -> Void
        typealias InitTouchFn = @convention(c) (Unmanaged<AnyObject>, Selector, CGPoint, Double) -> Unmanaged<AnyObject>?
        typealias MoveFn = @convention(c) (AnyObject, Selector, CGPoint, Double) -> Void
        typealias LiftFn = @convention(c) (AnyObject, Selector, Double) -> Void
        typealias CompletionBlock = @convention(block) (Bool, Unmanaged<AnyObject>?) -> Void
        typealias ExecFn = @convention(c) (AnyObject, Selector, AnyObject, CompletionBlock) -> Unmanaged<AnyObject>?

        guard
            let recordAllocMethod = class_getClassMethod(recordCls, allocSel),
            let pathAllocMethod = class_getClassMethod(pathCls, allocSel)
        else {
            return false
        }

        let allocRecord = unsafeBitCast(method_getImplementation(recordAllocMethod), to: AllocFn.self)
        let allocPath = unsafeBitCast(method_getImplementation(pathAllocMethod), to: AllocFn.self)
        let initRecord = unsafeBitCast(method_getImplementation(initRecordMethod), to: InitRecordFn.self)
        let addPath = unsafeBitCast(method_getImplementation(addPathMethod), to: AddPathFn.self)
        let initTouch = unsafeBitCast(method_getImplementation(initTouchMethod), to: InitTouchFn.self)
        let moveTouch = unsafeBitCast(method_getImplementation(moveMethod), to: MoveFn.self)
        let liftTouch = unsafeBitCast(method_getImplementation(liftMethod), to: LiftFn.self)
        let execEvent = unsafeBitCast(method_getImplementation(execMethod), to: ExecFn.self)

        let rawPath = allocPath(pathCls, allocSel)
        guard let pathObj = initTouch(rawPath, initTouchSel, start, 0.0)?.takeRetainedValue() else {
            return false
        }

        var totalEventSec = max(0.015, durationSec)
        if let endPt = end {
            // Smooth 60-120Hz multi-step path starting immediately at t=0.0 with zero artificial
            // pre-drag stall, plus optional hold at endPt ONLY when explicitly requested (e.g. AppSwitch).
            // Keeping `holdSec == 0.0` for normal swipes preserves native iOS UIScrollView momentum!
            let dur = max(0.05, durationSec)
            let clampedHold = max(0.0, holdSec)
            let steps = max(6, min(60, Int((dur * 90.0).rounded())))
            for s in 1...steps {
                let frac = Double(s) / Double(steps)
                let pt = CGPoint(
                    x: start.x + (endPt.x - start.x) * frac,
                    y: start.y + (endPt.y - start.y) * frac
                )
                moveTouch(pathObj, moveSel, pt, dur * frac)
            }
            totalEventSec = dur + clampedHold
            if clampedHold > 0.0 {
                moveTouch(pathObj, moveSel, endPt, totalEventSec)
            }
            liftTouch(pathObj, liftSel, totalEventSec)
        } else {
            liftTouch(pathObj, liftSel, totalEventSec)
        }

        let rawRecord = allocRecord(recordCls, allocSel)
        guard let recordObj = initRecord(rawRecord, initRecordSel, name as NSString, orientationRaw)?.takeRetainedValue() else {
            return false
        }
        addPath(recordObj, addPathSel, pathObj)

        let sema = DispatchSemaphore(value: 0)
        var synthOk = false
        let block: CompletionBlock = { succeeded, errObj in
            synthOk = succeeded && (errObj == nil)
            if !synthOk {
                NSLog("MGO_IOS_RUNNER_SYNTH_FAILED name=%@ succeeded=%d has_err=%d", name, succeeded ? 1 : 0, errObj != nil ? 1 : 0)
            }
            sema.signal()
        }
        _ = execEvent(synthObj, execSel, recordObj, block)
        let waitSec = max(1.5, totalEventSec + 1.5)
        return sema.wait(timeout: .now() + waitSec) == .success && synthOk
    }

    /// Dispatches a prepared `XCPointerEventPath` through `XCUIDevice.shared.eventSynthesizer`
    /// (`XCSynthesizedEventRecord` + `synthesizeEvent:completion:`), completely bypassing
    /// per-app AX quiescence and stale `activeBundleId` lookups.
    private func dispatchFastEventPath(
        name: String,
        pathObj: AnyObject,
        orientationRaw: Int,
        waitSec: Double
    ) -> Bool {
        guard let recordCls = NSClassFromString("XCSynthesizedEventRecord") as? NSObject.Type else {
            return false
        }
        let synthSel = Selector(("eventSynthesizer"))
        guard XCUIDevice.shared.responds(to: synthSel),
              let synthObj = XCUIDevice.shared.perform(synthSel)?.takeUnretainedValue()
        else {
            return false
        }

        let allocSel = Selector(("alloc"))
        let initRecordSel = Selector(("initWithName:interfaceOrientation:"))
        let addPathSel = Selector(("addPointerEventPath:"))
        let execSel = Selector(("synthesizeEvent:completion:"))

        guard
            let recordAllocMethod = class_getClassMethod(recordCls, allocSel),
            let initRecordMethod = class_getInstanceMethod(recordCls, initRecordSel),
            let addPathMethod = class_getInstanceMethod(recordCls, addPathSel),
            let synthClass: AnyClass = object_getClass(synthObj),
            let execMethod = class_getInstanceMethod(synthClass, execSel)
        else {
            return false
        }

        typealias AllocFn = @convention(c) (AnyClass, Selector) -> Unmanaged<AnyObject>
        typealias InitRecordFn = @convention(c) (Unmanaged<AnyObject>, Selector, NSString, Int) -> Unmanaged<AnyObject>?
        typealias AddPathFn = @convention(c) (AnyObject, Selector, AnyObject) -> Void
        typealias CompletionBlock = @convention(block) (Bool, Unmanaged<AnyObject>?) -> Void
        typealias ExecFn = @convention(c) (AnyObject, Selector, AnyObject, CompletionBlock) -> Unmanaged<AnyObject>?

        let allocRecord = unsafeBitCast(method_getImplementation(recordAllocMethod), to: AllocFn.self)
        let initRecord = unsafeBitCast(method_getImplementation(initRecordMethod), to: InitRecordFn.self)
        let addPath = unsafeBitCast(method_getImplementation(addPathMethod), to: AddPathFn.self)
        let execEvent = unsafeBitCast(method_getImplementation(execMethod), to: ExecFn.self)

        let rawRecord = allocRecord(recordCls, allocSel)
        guard let recordObj = initRecord(rawRecord, initRecordSel, name as NSString, orientationRaw)?.takeRetainedValue() else {
            return false
        }
        addPath(recordObj, addPathSel, pathObj)

        let sema = DispatchSemaphore(value: 0)
        var synthOk = false
        let block: CompletionBlock = { succeeded, errObj in
            synthOk = succeeded && (errObj == nil)
            if !synthOk {
                NSLog("MGO_IOS_RUNNER_SYNTH_FAILED name=%@ succeeded=%d has_err=%d", name, succeeded ? 1 : 0, errObj != nil ? 1 : 0)
            }
            sema.signal()
        }
        _ = execEvent(synthObj, execSel, recordObj, block)
        return sema.wait(timeout: .now() + waitSec) == .success && synthOk
    }

    /// App-agnostic zero-AX text injection via `XCPointerEventPath.initForTextInput` +
    /// `typeText:atOffset:typingSpeed:shouldRedact:`. Works regardless of which app is foreground
    /// (including apps opened by tapping an icon without `/launch`) and redacts text from XCTest logs.
    private func synthesizeFastText(
        _ text: String,
        typingSpeed: UInt = 60,
        orientationRaw: Int
    ) -> Bool {
        guard let pathCls = NSClassFromString("XCPointerEventPath") as? NSObject.Type else {
            return false
        }
        let allocSel = Selector(("alloc"))
        let initTextSel = Selector(("initForTextInput"))
        let typeTextSel = Selector(("typeText:atOffset:typingSpeed:shouldRedact:"))
        guard
            let pathAllocMethod = class_getClassMethod(pathCls, allocSel),
            let initTextMethod = class_getInstanceMethod(pathCls, initTextSel),
            let typeTextMethod = class_getInstanceMethod(pathCls, typeTextSel)
        else {
            return false
        }

        typealias AllocFn = @convention(c) (AnyClass, Selector) -> Unmanaged<AnyObject>
        typealias InitTextFn = @convention(c) (Unmanaged<AnyObject>, Selector) -> Unmanaged<AnyObject>?
        typealias TypeTextFn = @convention(c) (AnyObject, Selector, NSString, Double, UInt, Bool) -> Void

        let allocPath = unsafeBitCast(method_getImplementation(pathAllocMethod), to: AllocFn.self)
        let initText = unsafeBitCast(method_getImplementation(initTextMethod), to: InitTextFn.self)
        let typeText = unsafeBitCast(method_getImplementation(typeTextMethod), to: TypeTextFn.self)

        let rawPath = allocPath(pathCls, allocSel)
        guard let pathObj = initText(rawPath, initTextSel)?.takeRetainedValue() else {
            return false
        }
        typeText(pathObj, typeTextSel, text as NSString, 0.0, typingSpeed, true)
        let waitSec = max(2.0, Double(text.count) / 40.0 + 2.0)
        return dispatchFastEventPath(
            name: "mgo-text",
            pathObj: pathObj,
            orientationRaw: orientationRaw,
            waitSec: waitSec
        )
    }

    /// App-agnostic zero-AX key + modifier synthesis via `XCPointerEventPath.initForTextInput` +
    /// `typeKey:modifiers:atOffset:`. Works for Enter, Backspace, Delete, Tab, Escape, Arrows, and
    /// `Cmd+A/C/V/X/Z` across all foreground apps on iOS 16..18+.
    private func synthesizeFastKey(
        _ key: String,
        modifiers: UInt,
        orientationRaw: Int
    ) -> Bool {
        guard let pathCls = NSClassFromString("XCPointerEventPath") as? NSObject.Type else {
            return false
        }
        let allocSel = Selector(("alloc"))
        let initTextSel = Selector(("initForTextInput"))
        let typeKeySel = Selector(("typeKey:modifiers:atOffset:"))
        guard
            let pathAllocMethod = class_getClassMethod(pathCls, allocSel),
            let initTextMethod = class_getInstanceMethod(pathCls, initTextSel),
            let typeKeyMethod = class_getInstanceMethod(pathCls, typeKeySel)
        else {
            return false
        }

        typealias AllocFn = @convention(c) (AnyClass, Selector) -> Unmanaged<AnyObject>
        typealias InitTextFn = @convention(c) (Unmanaged<AnyObject>, Selector) -> Unmanaged<AnyObject>?
        typealias TypeKeyFn = @convention(c) (AnyObject, Selector, NSString, UInt, Double) -> Void

        let allocPath = unsafeBitCast(method_getImplementation(pathAllocMethod), to: AllocFn.self)
        let initText = unsafeBitCast(method_getImplementation(initTextMethod), to: InitTextFn.self)
        let typeKey = unsafeBitCast(method_getImplementation(typeKeyMethod), to: TypeKeyFn.self)

        let rawPath = allocPath(pathCls, allocSel)
        guard let pathObj = initText(rawPath, initTextSel)?.takeRetainedValue() else {
            return false
        }
        typeKey(pathObj, typeKeySel, key as NSString, modifiers, 0.0)
        return dispatchFastEventPath(
            name: "mgo-key",
            pathObj: pathObj,
            orientationRaw: orientationRaw,
            waitSec: 2.0
        )
    }

    /// Resolves the true currently foreground iOS application via `XCUIDevice.accessibilityInterface`
    /// (iOS 17/18+) or `XCAXClient_iOS.sharedClient` (iOS 16) so fallback `typeText`/`typeKey` and
    /// `/tree` never target a stale `"com.apple.springboard"` bundle ID after the user taps an app icon.
    private func resolveForegroundApplication() -> XCUIApplication {
        if let fgBundleId = resolveActiveForegroundBundleId() {
            activeBundleId = fgBundleId
            return XCUIApplication(bundleIdentifier: fgBundleId)
        }
        return XCUIApplication(bundleIdentifier: activeBundleId)
    }

    private func resolveActiveForegroundBundleId() -> String? {
        var axClient: AnyObject? = nil
        let accessSel = Selector(("accessibilityInterface"))
        if XCUIDevice.shared.responds(to: accessSel) {
            axClient = XCUIDevice.shared.perform(accessSel)?.takeUnretainedValue()
        }
        if axClient == nil, let cls = NSClassFromString("XCAXClient_iOS") as? NSObject.Type {
            let sharedSel = Selector(("sharedClient"))
            if cls.responds(to: sharedSel) {
                axClient = cls.perform(sharedSel)?.takeUnretainedValue()
            }
        }
        guard let client = axClient else {
            return nil
        }

        let activeApps: [AnyObject]
        let fgSel = Selector(("activeForegroundApplications"))
        let allSel = Selector(("activeApplications"))
        if client.responds(to: fgSel),
           let arr = client.perform(fgSel)?.takeUnretainedValue() as? [AnyObject],
           !arr.isEmpty
        {
            activeApps = arr
        } else if client.responds(to: allSel),
                  let arr = client.perform(allSel)?.takeUnretainedValue() as? [AnyObject]
        {
            activeApps = arr
        } else {
            return nil
        }

        let selfBundle = Bundle.main.bundleIdentifier ?? ""
        for entry in activeApps {
            if let bid = extractBundleId(from: entry),
               !bid.isEmpty,
               bid != "com.apple.springboard",
               bid != selfBundle
            {
                return bid
            }
        }
        return nil
    }

    private func extractBundleId(from entry: AnyObject) -> String? {
        for selName in ["bundleID", "bundleIdentifier"] {
            let sel = Selector((selName))
            if entry.responds(to: sel),
               let str = entry.perform(sel)?.takeUnretainedValue() as? String,
               !str.isEmpty
            {
                return str
            }
        }
        let pidSel = Selector(("processIdentifier"))
        if let entryCls: AnyClass = object_getClass(entry),
           let pidMethod = class_getInstanceMethod(entryCls, pidSel)
        {
            typealias PidFn = @convention(c) (AnyObject, Selector) -> Int32
            let getPid = unsafeBitCast(method_getImplementation(pidMethod), to: PidFn.self)
            let pid = getPid(entry, pidSel)
            if pid > 0, let bid = bundleIdForProcessIdentifier(pid) {
                return bid
            }
        }
        return nil
    }

    private func bundleIdForProcessIdentifier(_ pid: Int32) -> String? {
        let monSel = Selector(("applicationMonitor"))
        guard XCUIDevice.shared.responds(to: monSel),
              let monitor = XCUIDevice.shared.perform(monSel)?.takeUnretainedValue(),
              let monCls: AnyClass = object_getClass(monitor)
        else {
            return nil
        }
        let procSel = Selector(("applicationProcessWithPID:"))
        guard let procMethod = class_getInstanceMethod(monCls, procSel) else {
            return nil
        }
        typealias ProcFn = @convention(c) (AnyObject, Selector, Int32) -> Unmanaged<AnyObject>?
        let getProc = unsafeBitCast(method_getImplementation(procMethod), to: ProcFn.self)
        guard let proc = getProc(monitor, procSel, pid)?.takeUnretainedValue() else {
            return nil
        }
        let bidSel = Selector(("bundleID"))
        if proc.responds(to: bidSel),
           let bid = proc.perform(bidSel)?.takeUnretainedValue() as? String,
           !bid.isEmpty
        {
            return bid
        }
        return nil
    }

    /// Returns `true` when text should be delivered via `UIPasteboard.general` + `Cmd+V` instead
    /// of direct HID `typeText`:
    /// - Any non-ASCII text (Chinese/CJK, Unicode, Emoji) or control/multiline (`\n`, `\r`, `\t`)
    /// - Any multi-character non-digit string (prevents iOS Chinese Pinyin soft IME preedit
    ///   interception on pasted words/URLs while keeping single ASCII chars and all-digit PIN
    ///   codes on direct HID typing so lockscreen passcodes work without clipboard support).
    private static func shouldUseClipboardPaste(_ text: String) -> Bool {
        if text.isEmpty {
            return false
        }
        let hasNonAsciiOrControl = text.unicodeScalars.contains { scalar in
            !scalar.isASCII || scalar.value < 0x20 || scalar.value == 0x7F
        }
        if hasNonAsciiOrControl {
            return true
        }
        if text.count == 1 {
            return false
        }
        let allDigits = text.unicodeScalars.allSatisfy { $0.value >= 48 && $0.value <= 57 }
        return !allDigits
    }

    private func performKeyInput(_ key: String, modifiers: UInt) -> Bool {
        let orient = currentInterfaceOrientation(frameWidth: nil, frameHeight: nil)
        if synthesizeFastKey(key, modifiers: modifiers, orientationRaw: orient) {
            return true
        }
        let app = resolveForegroundApplication()
        app.typeKey(key, modifierFlags: XCUIElement.KeyModifierFlags(rawValue: modifiers))
        return false
    }

    private func performUniversalWake() -> String {
        // Best-effort user-presence nudge on iOS versions supporting it, followed by
        // `XCUIDevice.shared.press(.home)` which reliably wakes sleeping screens on both
        // Face ID and Home-button iPhones without ever toggling an awake screen to sleep.
        let presenceSel = Selector(("_simulateUserPresence:"))
        if let devCls: AnyClass = object_getClass(XCUIDevice.shared),
           let method = class_getInstanceMethod(devCls, presenceSel)
        {
            typealias PresenceFn = @convention(c) (AnyObject, Selector, Bool) -> Void
            let fn = unsafeBitCast(method_getImplementation(method), to: PresenceFn.self)
            fn(XCUIDevice.shared, presenceSel, true)
        }
        XCUIDevice.shared.press(.home)
        activeBundleId = "com.apple.springboard"
        return "presence_and_home"
    }

    private func recordedFailureResponse(action: String) -> (String, String, Data)? {
        issueLock.lock()
        let detail = lastRequestIssue
        issueLock.unlock()
        guard let detail = detail, !detail.isEmpty else {
            return nil
        }
        return jsonResponse(
            status: "422 Unprocessable Entity",
            object: [
                "ok": false,
                "error": "xcuitest_failure",
                "action": action,
                "detail": detail,
            ]
        )
    }

    private func mapToPoints(
        x: Double,
        y: Double,
        metrics: (widthPt: Double, heightPt: Double, scale: Double),
        frameWidth: Double?,
        frameHeight: Double?
    ) -> CGVector {
        if let fw = frameWidth, let fh = frameHeight, fw > 0, fh > 0 {
            let px = max(0.0, min(metrics.widthPt - 1.0, (x / fw) * metrics.widthPt))
            let py = max(0.0, min(metrics.heightPt - 1.0, (y / fh) * metrics.heightPt))
            return CGVector(dx: px, dy: py)
        }
        return CGVector(
            dx: max(0.0, min(metrics.widthPt - 1.0, x)),
            dy: max(0.0, min(metrics.heightPt - 1.0, y))
        )
    }

    /// Returns the Apple hardware ProductType (e.g. `"iPhone13,3"`) via POSIX `uname`.
    private static func hardwareProductType() -> String? {
        var systemInfo = utsname()
        uname(&systemInfo)
        let machineMirror = Mirror(reflecting: systemInfo.machine)
        let identifier = machineMirror.children.reduce(into: "") { acc, element in
            guard let value = element.value as? Int8, value != 0 else { return }
            acc.append(String(UnicodeScalar(UInt8(value))))
        }
        return identifier.isEmpty ? nil : identifier
    }

    /// Returns `true` for physical Home-button iPhones (iPhone 1..8 Plus, SE 1/2/3) where bottom
    /// edge swipe opens Control Center instead of App Switcher and `appswitch` uses double Home.
    private static func isHomeButtonIPhone(_ productType: String?) -> Bool {
        guard let pt = productType?.trimmingCharacters(in: .whitespacesAndNewlines), !pt.isEmpty else {
            return false
        }
        switch pt {
        case "iPhone10,1", "iPhone10,2", "iPhone10,4", "iPhone10,5", "iPhone12,8", "iPhone14,6":
            return true
        default:
            if pt.hasPrefix("iPhone"),
               let majorPart = pt.dropFirst("iPhone".count).split(separator: ",").first,
               let major = Int(majorPart),
               major <= 9
            {
                return true
            }
            return false
        }
    }

    /// Safely reads `UIScreen.main` display corner radius in logical points when supported.
    /// Returns `nil` when `0.0` (e.g. legacy 320x480 compatibility mode) so the host never
    /// overwrites accurate hardware `ProductType` corner radii with `[0, 0, 0, 0]`.
    private static func displayCornerRadiusPt() -> Double? {
        let key = ["_", "display", "Corner", "Radius"].joined()
        let sel = NSSelectorFromString(key)
        guard UIScreen.main.responds(to: sel),
              let num = UIScreen.main.value(forKey: key) as? NSNumber
        else {
            return nil
        }
        let pt = num.doubleValue
        guard pt.isFinite && pt > 0.0 && pt <= 120.0 else { return nil }
        return pt
    }

    private func executeOnMain(method: String, path: String, body: Data) -> (String, String, Data) {
        issueLock.lock()
        inFlightRequest = true
        lastRequestIssue = nil
        issueLock.unlock()
        defer {
            issueLock.lock()
            inFlightRequest = false
            lastRequestIssue = nil
            issueLock.unlock()
        }
        switch (method, path) {
        case ("GET", "/health"):
            let m = healthScreenMetrics()
            var payload: [String: Any] = [
                "ok": true,
                "runner": "mgo-ios-xcuitest",
                "version": "0.2.0",
                "keep_alive": true,
                "zero_ax_health": true,
                "orientation": m.isLandscape ? "landscape" : "portrait",
                "screen_points": ["width": Int(m.widthPt.rounded()), "height": Int(m.heightPt.rounded())],
                "screen_pixels": ["width": Int((m.widthPt * m.scale).rounded()), "height": Int((m.heightPt * m.scale).rounded())],
                "scale": m.scale,
                "active_bundle_id": activeBundleId,
            ]
            if let productType = Self.hardwareProductType() {
                payload["product_type"] = productType
            }
            if let cornerPt = Self.displayCornerRadiusPt() {
                payload["display_corner_radius_pt"] = cornerPt
                payload["display_corner_radius_px"] = (cornerPt * m.scale).rounded()
            }
            return jsonResponse(status: "200 OK", object: payload)

        case ("GET", "/screenshot"):
            let png = XCUIScreen.main.screenshot().pngRepresentation
            return ("200 OK", "image/png", png)

        case ("GET", "/tree"):
            let m = screenMetrics()
            let app = resolveForegroundApplication()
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
            let t0 = DispatchTime.now().uptimeNanoseconds
            let m = screenMetrics(frameWidth: req.frame_width, frameHeight: req.frame_height)
            let pt = mapToPoints(x: req.x, y: req.y, metrics: m, frameWidth: req.frame_width, frameHeight: req.frame_height)
            let orient = currentInterfaceOrientation(frameWidth: req.frame_width, frameHeight: req.frame_height)
            let fast = synthesizeFastTouchPath(
                name: "mgo-tap",
                start: CGPoint(x: pt.dx, y: pt.dy),
                end: nil,
                durationSec: 0.015,
                orientationRaw: orient,
                holdSec: 0.0
            )
            if !fast {
                fallbackSpringboardOrigin().withOffset(pt).tap()
            }
            if let fail = recordedFailureResponse(action: "tap") {
                return fail
            }
            let execMs = Double(DispatchTime.now().uptimeNanoseconds - t0) / 1_000_000.0
            return jsonResponse(status: "200 OK", object: ["ok": true, "action": "tap", "pt_x": pt.dx, "pt_y": pt.dy, "fast_synth": fast, "exec_ms": execMs])

        case ("POST", "/swipe"):
            guard let req = try? JSONDecoder().decode(SwipeRequest.self, from: body) else {
                return jsonResponse(status: "400 Bad Request", object: ["ok": false, "error": "invalid_swipe_json"])
            }
            let t0 = DispatchTime.now().uptimeNanoseconds
            let m = screenMetrics(frameWidth: req.frame_width, frameHeight: req.frame_height)
            let p1 = mapToPoints(x: req.x1, y: req.y1, metrics: m, frameWidth: req.frame_width, frameHeight: req.frame_height)
            let p2 = mapToPoints(x: req.x2, y: req.y2, metrics: m, frameWidth: req.frame_width, frameHeight: req.frame_height)
            let dist = hypot(p2.dx - p1.dx, p2.dy - p1.dy)
            let isInteractive = req.interactive ?? (req.duration_ms == nil || (req.duration_ms ?? 180.0) <= 1500.0)
            let rawDurSec = (req.duration_ms ?? 180.0) / 1000.0
            // Faithful velocity matching across slow drags and brisk flicks (250..2500 pt/s)
            // with zero pre-drag pause and zero end-of-swipe hold so iOS native inertia/momentum
            // matches the user's real finger pace and amplitude.
            let velocityPtPerSec: Double
            let durSec: Double
            if isInteractive {
                let clampedDur = max(0.05, min(1.5, rawDurSec))
                let rawVel = dist / clampedDur
                velocityPtPerSec = max(250.0, min(2500.0, rawVel))
                durSec = dist > 1.0 ? max(0.05, min(1.5, dist / velocityPtPerSec)) : clampedDur
            } else {
                durSec = max(0.05, min(3.0, rawDurSec))
                velocityPtPerSec = max(120.0, dist / durSec)
            }
            let orient = currentInterfaceOrientation(frameWidth: req.frame_width, frameHeight: req.frame_height)
            let fast = synthesizeFastTouchPath(
                name: "mgo-swipe",
                start: CGPoint(x: p1.dx, y: p1.dy),
                end: CGPoint(x: p2.dx, y: p2.dy),
                durationSec: durSec,
                orientationRaw: orient,
                holdSec: 0.0
            )
            if !fast {
                let origin = fallbackSpringboardOrigin()
                let start = origin.withOffset(p1)
                let end = origin.withOffset(p2)
                let velocity = XCUIGestureVelocity(velocityPtPerSec)
                start.press(forDuration: 0.0, thenDragTo: end, withVelocity: velocity, thenHoldForDuration: 0.0)
            }
            if let fail = recordedFailureResponse(action: "swipe") {
                return fail
            }
            let execMs = Double(DispatchTime.now().uptimeNanoseconds - t0) / 1_000_000.0
            return jsonResponse(status: "200 OK", object: [
                "ok": true,
                "action": "swipe",
                "fast_synth": fast,
                "velocity_pt_s": velocityPtPerSec,
                "duration_ms": durSec * 1000.0,
                "exec_ms": execMs,
            ])

        case ("POST", "/key"):
            guard let req = try? JSONDecoder().decode(KeyRequest.self, from: body) else {
                return jsonResponse(status: "400 Bad Request", object: ["ok": false, "error": "invalid_key_json"])
            }
            let normalizedKey = req.key.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            let cmdFlag = XCUIElement.KeyModifierFlags.command.rawValue
            switch normalizedKey {
            case "home":
                XCUIDevice.shared.press(.home)
                activeBundleId = "com.apple.springboard"
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "home"])
            case "volume_up":
                XCUIDevice.shared.press(.volumeUp)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "volume_up"])
            case "volume_down":
                XCUIDevice.shared.press(.volumeDown)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "volume_down"])
            case "back":
                let m = screenMetrics()
                let orient = currentInterfaceOrientation(frameWidth: nil, frameHeight: nil)
                let startPt = CGPoint(x: 2.0, y: m.heightPt * 0.50)
                let endPt = CGPoint(x: m.widthPt * 0.55, y: m.heightPt * 0.50)
                let fast = synthesizeFastTouchPath(
                    name: "mgo-back",
                    start: startPt,
                    end: endPt,
                    durationSec: 0.14,
                    orientationRaw: orient,
                    holdSec: 0.0
                )
                if !fast {
                    let origin = fallbackSpringboardOrigin()
                    let start = origin.withOffset(CGVector(dx: startPt.x, dy: startPt.y))
                    let end = origin.withOffset(CGVector(dx: endPt.x, dy: endPt.y))
                    start.press(forDuration: 0.01, thenDragTo: end, withVelocity: XCUIGestureVelocity(800.0), thenHoldForDuration: 0.0)
                }
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "back", "fast_synth": fast])
            case "appswitch", "app_switch", "appswitcher", "app_switcher", "recents", "recent", "recentapps", "recent_apps", "overview", "multitask":
                if Self.isHomeButtonIPhone(Self.hardwareProductType()) {
                    XCUIDevice.shared.press(.home)
                    XCUIDevice.shared.press(.home)
                    if let fail = recordedFailureResponse(action: "key") { return fail }
                    return jsonResponse(status: "200 OK", object: ["ok": true, "key": "appswitch", "method": "double_home"])
                }
                let m = screenMetrics()
                let orient = currentInterfaceOrientation(frameWidth: nil, frameHeight: nil)
                let startPt = CGPoint(x: m.widthPt * 0.50, y: max(1.0, m.heightPt - 2.0))
                let endPt = CGPoint(x: m.widthPt * 0.50, y: m.heightPt * 0.62)
                let fast = synthesizeFastTouchPath(
                    name: "mgo-appswitch",
                    start: startPt,
                    end: endPt,
                    durationSec: 0.40,
                    orientationRaw: orient,
                    holdSec: 0.45
                )
                if !fast {
                    let origin = fallbackSpringboardOrigin()
                    let start = origin.withOffset(CGVector(dx: startPt.x, dy: startPt.y))
                    let end = origin.withOffset(CGVector(dx: endPt.x, dy: endPt.y))
                    start.press(forDuration: 0.02, thenDragTo: end, withVelocity: XCUIGestureVelocity(400.0), thenHoldForDuration: 0.45)
                }
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "appswitch", "fast_synth": fast])
            case "enter", "return":
                let fast = performKeyInput(XCUIKeyboardKey.return.rawValue, modifiers: 0)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "enter", "fast_synth": fast])
            case "backspace", "del":
                let fast = performKeyInput(XCUIKeyboardKey.delete.rawValue, modifiers: 0)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "backspace", "fast_synth": fast])
            case "delete", "forward_del", "forwarddelete", "forward_delete":
                let fast = performKeyInput(XCUIKeyboardKey.forwardDelete.rawValue, modifiers: 0)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "delete", "fast_synth": fast])
            case "tab":
                let fast = performKeyInput(XCUIKeyboardKey.tab.rawValue, modifiers: 0)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "tab", "fast_synth": fast])
            case "space":
                let fast = performKeyInput(XCUIKeyboardKey.space.rawValue, modifiers: 0)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "space", "fast_synth": fast])
            case "escape", "esc":
                let fast = performKeyInput(XCUIKeyboardKey.escape.rawValue, modifiers: 0)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "escape", "fast_synth": fast])
            case "up", "arrowup", "arrow_up", "dpad_up":
                let fast = performKeyInput(XCUIKeyboardKey.upArrow.rawValue, modifiers: 0)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "up", "fast_synth": fast])
            case "down", "arrowdown", "arrow_down", "dpad_down":
                let fast = performKeyInput(XCUIKeyboardKey.downArrow.rawValue, modifiers: 0)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "down", "fast_synth": fast])
            case "left", "arrowleft", "arrow_left", "dpad_left":
                let fast = performKeyInput(XCUIKeyboardKey.leftArrow.rawValue, modifiers: 0)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "left", "fast_synth": fast])
            case "right", "arrowright", "arrow_right", "dpad_right":
                let fast = performKeyInput(XCUIKeyboardKey.rightArrow.rawValue, modifiers: 0)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "right", "fast_synth": fast])
            case "select_all", "selectall", "ctrl_a", "cmd_a":
                let fast = performKeyInput("a", modifiers: cmdFlag)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "select_all", "fast_synth": fast])
            case "copy", "ctrl_c", "cmd_c":
                let fast = performKeyInput("c", modifiers: cmdFlag)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "copy", "fast_synth": fast])
            case "paste", "ctrl_v", "cmd_v":
                let fast = performKeyInput("v", modifiers: cmdFlag)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "paste", "fast_synth": fast])
            case "cut", "ctrl_x", "cmd_x":
                let fast = performKeyInput("x", modifiers: cmdFlag)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "cut", "fast_synth": fast])
            case "undo", "ctrl_z", "cmd_z":
                let fast = performKeyInput("z", modifiers: cmdFlag)
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "undo", "fast_synth": fast])
            case "wake", "wakeup", "wake_up":
                let method = performUniversalWake()
                if let fail = recordedFailureResponse(action: "key") { return fail }
                return jsonResponse(status: "200 OK", object: ["ok": true, "key": "wake", "method": method])
            default:
                return jsonResponse(status: "400 Bad Request", object: ["ok": false, "error": "unsupported_key"])
            }

        case ("POST", "/text"):
            guard let req = try? JSONDecoder().decode(TextRequest.self, from: body) else {
                return jsonResponse(status: "400 Bad Request", object: ["ok": false, "error": "invalid_text_json"])
            }
            guard !req.text.isEmpty else {
                return jsonResponse(status: "400 Bad Request", object: ["ok": false, "error": "empty_text"])
            }
            let t0 = DispatchTime.now().uptimeNanoseconds
            let orient = currentInterfaceOrientation(frameWidth: nil, frameHeight: nil)
            let usePaste = Self.shouldUseClipboardPaste(req.text)
            let fast: Bool
            if usePaste {
                UIPasteboard.general.string = req.text
                // Brief settle so iOS pasteboardd publishes the clipboard before Cmd+V is dispatched.
                usleep(35_000)
                let cmdFlag = XCUIElement.KeyModifierFlags.command.rawValue
                if synthesizeFastKey("v", modifiers: cmdFlag, orientationRaw: orient) {
                    fast = true
                } else {
                    let app = resolveForegroundApplication()
                    app.typeKey("v", modifierFlags: .command)
                    fast = false
                }
            } else {
                if synthesizeFastText(req.text, typingSpeed: 60, orientationRaw: orient) {
                    fast = true
                } else {
                    let app = resolveForegroundApplication()
                    app.typeText(req.text)
                    fast = false
                }
            }
            if let fail = recordedFailureResponse(action: "text") {
                return fail
            }
            let execMs = Double(DispatchTime.now().uptimeNanoseconds - t0) / 1_000_000.0
            return jsonResponse(status: "200 OK", object: [
                "ok": true,
                "action": "text",
                "mode": usePaste ? "clipboard_paste" : "direct_hid",
                "fast_synth": fast,
                "exec_ms": execMs,
            ])

        case ("POST", "/launch"):
            guard let req = try? JSONDecoder().decode(LaunchRequest.self, from: body) else {
                return jsonResponse(status: "400 Bad Request", object: ["ok": false, "error": "invalid_launch_json"])
            }
            guard Self.isValidBundleId(req.bundle_id) else {
                return jsonResponse(status: "400 Bad Request", object: ["ok": false, "error": "invalid_bundle_id"])
            }
            let app = XCUIApplication(bundleIdentifier: req.bundle_id)
            app.activate()
            if let fail = recordedFailureResponse(action: "launch") {
                return fail
            }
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

    private func sendResponse(
        conn: NWConnection,
        status: String,
        contentType: String,
        body: Data,
        keepAlive: Bool,
        leftover: Data
    ) {
        let connHeader = keepAlive ? "Connection: keep-alive\r\nKeep-Alive: timeout=60" : "Connection: close"
        let header = "HTTP/1.1 \(status)\r\nContent-Type: \(contentType)\r\nContent-Length: \(body.count)\r\n\(connHeader)\r\n\r\n"
        var resp = Data(header.utf8)
        resp.append(body)
        conn.send(content: resp, completion: .contentProcessed { [weak self] err in
            if keepAlive && err == nil {
                self?.netQueue.async {
                    self?.beginNextRequest(conn: conn, buffer: leftover, isReused: true)
                }
            } else {
                conn.cancel()
            }
        })
    }
}
