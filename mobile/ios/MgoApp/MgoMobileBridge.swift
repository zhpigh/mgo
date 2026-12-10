// SPDX-License-Identifier: Apache-2.0
//
// Ultra-thin Swift bridge over crates/mgo-mobile-ffi C-ABI + native URLSessionWebSocketTask
// mirror client. Zero third-party Swift packages; all crypto, LAN discovery, lease/fencing,
// and protocol logic live in the shared Rust core.

import Foundation
import Combine

// MARK: - Wire Models (matching mgo-core / mgo-daemon JSON)

struct MgoNodeInfoModel: Codable, Equatable {
    let nodeId: String
    let nodeName: String
    let platform: String
    let version: String
    let isMock: Bool

    enum CodingKeys: String, CodingKey {
        case nodeId = "node_id"
        case nodeName = "node_name"
        case platform, version
        case isMock = "is_mock"
    }
}

struct DiscoveredPeerModel: Codable, Identifiable, Equatable {
    var id: String { nodeId }
    let nodeId: String
    let displayName: String
    let platform: String
    let peerAddr: String
    let protocolVersion: Int
    let identityPubkeyHex: String
    let lastSeenMs: UInt64

    enum CodingKeys: String, CodingKey {
        case nodeId = "node_id"
        case displayName = "display_name"
        case platform
        case peerAddr = "peer_addr"
        case protocolVersion = "protocol_version"
        case identityPubkeyHex = "identity_pubkey_hex"
        case lastSeenMs = "last_seen_ms"
    }
}

struct PairedPeerModel: Codable, Identifiable, Equatable {
    var id: String { peerId }
    let peerId: String
    let peerName: String
    let baseUrl: String
    let platform: String
    let state: String
    let scopes: [String]

    enum CodingKeys: String, CodingKey {
        case peerId = "peer_id"
        case peerName = "peer_name"
        case baseUrl = "base_url"
        case platform, state, scopes
    }
}

struct DeviceDescriptorModel: Codable, Identifiable, Equatable {
    let id: String
    let name: String
    let platform: String
    let targetKind: String
    let state: String
    let isMock: Bool
    let width: Int
    let height: Int
    let remotePeerId: String?
    let detail: String?

    enum CodingKeys: String, CodingKey {
        case id, name, platform
        case targetKind = "target_kind"
        case state
        case isMock = "is_mock"
        case width, height
        case remotePeerId = "remote_peer_id"
        case detail
    }
}

struct DiscoverSnapshotModel: Codable {
    let ok: Bool
    let baseUrl: String?
    let peerBaseUrl: String?
    let node: MgoNodeInfoModel?
    let discoveredPeers: [DiscoveredPeerModel]?
    let pairedPeers: [PairedPeerModel]?
    let devices: [DeviceDescriptorModel]?
    let code: String?
    let error: String?

    enum CodingKeys: String, CodingKey {
        case ok
        case baseUrl = "base_url"
        case peerBaseUrl = "peer_base_url"
        case node
        case discoveredPeers = "discovered_peers"
        case pairedPeers = "paired_peers"
        case devices, code, error
    }
}

struct ControlOwnerModel: Codable, Equatable {
    let kind: String
    let reason: String?
    let actor: String?
}

struct SessionViewModel: Codable, Identifiable, Equatable {
    var id: String { sessionId }
    let sessionId: String
    let deviceId: String
    let owner: ControlOwnerModel
    let fenceEpoch: UInt64
    let isMock: Bool

    enum CodingKeys: String, CodingKey {
        case sessionId = "session_id"
        case deviceId = "device_id"
        case owner
        case fenceEpoch = "fence_epoch"
        case isMock = "is_mock"
    }
}

struct GenericFfiResponse: Codable {
    let ok: Bool
    let code: String?
    let error: String?
}

// MARK: - C-ABI Engine Wrapper

/// Synchronized box owning the opaque Rust handle token so `deinit` can close the handle
/// synchronously without capturing `self` in any async closure or racing background FFI calls.
private final class MgoHandleBox {
    private let lock = NSLock()
    private var handle: OpaquePointer?

    func current() -> OpaquePointer? {
        lock.lock()
        defer { lock.unlock() }
        return handle
    }

    func setIfNil(_ newHandle: OpaquePointer) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        if handle != nil { return false }
        handle = newHandle
        return true
    }

    func takeAndStop() {
        lock.lock()
        let h = handle
        handle = nil
        lock.unlock()
        if let h {
            mgo_mobile_stop(h)
        }
    }

    deinit {
        takeAndStop()
    }
}

final class MgoMobileEngine: ObservableObject {
    @Published private(set) var isRunning: Bool = false
    @Published private(set) var baseUrl: String = ""
    @Published private(set) var discoveredPeers: [DiscoveredPeerModel] = []
    @Published private(set) var pairedPeers: [PairedPeerModel] = []
    @Published private(set) var devices: [DeviceDescriptorModel] = []
    @Published var lastError: String? = nil
    @Published var iosSelfControlEnabled: Bool = false {
        didSet {
            if isRunning { restartEngine() }
        }
    }

    private let handleBox = MgoHandleBox()
    private let ffiQueue = DispatchQueue(label: "dev.mgo.mobile.ffi", qos: .userInitiated)
    private var pollTimer: Timer?

    deinit {
        // NEVER capture `self` in any async block during deinit.
        let timer = pollTimer
        pollTimer = nil
        if let timer {
            if Thread.isMainThread {
                timer.invalidate()
            } else {
                DispatchQueue.main.async {
                    timer.invalidate()
                }
            }
        }
        handleBox.takeAndStop()
    }

    func start(nodeName: String = "iPhone", enableLanDiscovery: Bool = true) {
        if handleBox.current() != nil { return }

        var cfg: [String: Any] = [
            "bind_addr": "127.0.0.1:0",
            "mock": false,
            "node_name": nodeName,
            "platform": "ios",
            "enable_lan_discovery": enableLanDiscovery
        ]
        if iosSelfControlEnabled {
            // Honest Direction C2 boundary: strictly loopback XCUITest runner (Developer Mode only).
            cfg["ios_self_url"] = "http://127.0.0.1:8187"
        }

        let cfgJson = (try? JSONSerialization.data(withJSONObject: cfg))
            .flatMap { String(data: $0, encoding: .utf8) } ?? "{}"

        let ptr = cfgJson.withCString { mgo_mobile_start($0) }
        guard let validHandle = ptr else {
            DispatchQueue.main.async { [weak self] in
                self?.isRunning = false
                self?.lastError = "Failed to start embedded mgo-mobile-ffi loopback engine."
            }
            return
        }
        if !handleBox.setIfNil(validHandle) {
            mgo_mobile_stop(validHandle)
            return
        }

        let url = Self.takeCString(mgo_mobile_base_url(validHandle)) ?? ""
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            self.baseUrl = url
            self.isRunning = true
            self.lastError = nil
            self.refreshDiscovery()
            self.pollTimer?.invalidate()
            self.pollTimer = Timer.scheduledTimer(withTimeInterval: 2.0, repeats: true) { [weak self] _ in
                self?.refreshDiscovery()
            }
        }
    }

    func stop() {
        let timer = pollTimer
        pollTimer = nil
        if let timer {
            if Thread.isMainThread {
                timer.invalidate()
            } else {
                DispatchQueue.main.async {
                    timer.invalidate()
                }
            }
        }
        handleBox.takeAndStop()
        DispatchQueue.main.async { [weak self] in
            self?.isRunning = false
            self?.baseUrl = ""
        }
    }

    func restartEngine() {
        stop()
        start()
    }

    func refreshDiscovery() {
        let box = handleBox
        ffiQueue.async { [weak self] in
            guard let h = box.current() else { return }

            guard let raw = Self.takeCString(mgo_mobile_discover_peers_json(h)),
                  let data = raw.data(using: .utf8),
                  let snap = try? JSONDecoder().decode(DiscoverSnapshotModel.self, from: data)
            else {
                return
            }

            DispatchQueue.main.async { [weak self] in
                guard let self else { return }
                if snap.ok {
                    self.discoveredPeers = snap.discoveredPeers ?? []
                    self.pairedPeers = snap.pairedPeers ?? []
                    self.devices = snap.devices ?? []
                } else {
                    self.lastError = snap.error ?? snap.code
                }
            }
        }
    }

    func confirmPairing(peerUrl: String, pairingId: String, sixDigitCode: String, completion: @escaping (Result<String, Error>) -> Void) {
        let trimmedId = pairingId.trimmingCharacters(in: .whitespacesAndNewlines)
        let trimmedCode = sixDigitCode.trimmingCharacters(in: .whitespacesAndNewlines)
        let codePayload = trimmedId.isEmpty ? trimmedCode : "\(trimmedId):\(trimmedCode)"
        let box = handleBox

        ffiQueue.async { [weak self] in
            guard let h = box.current() else {
                DispatchQueue.main.async {
                    completion(.failure(NSError(domain: "mgo", code: -1, userInfo: [NSLocalizedDescriptionKey: "Engine not running"])))
                }
                return
            }

            let raw = peerUrl.withCString { uPtr in
                codePayload.withCString { cPtr in
                    Self.takeCString(mgo_mobile_pair_confirm_json(h, uPtr, cPtr))
                }
            } ?? "{\"ok\":false,\"error\":\"null FFI response\"}"

            let parsed = raw.data(using: .utf8).flatMap { try? JSONDecoder().decode(GenericFfiResponse.self, from: $0) }
            DispatchQueue.main.async { [weak self] in
                if parsed?.ok == true {
                    self?.refreshDiscovery()
                    completion(.success(raw))
                } else {
                    let msg = parsed?.error ?? parsed?.code ?? "Pairing confirmation rejected"
                    completion(.failure(NSError(domain: "mgo", code: -2, userInfo: [NSLocalizedDescriptionKey: msg])))
                }
            }
        }
    }

    func sendAction(sessionId: String, actionJson: String, completion: ((String) -> Void)? = nil) {
        let box = handleBox
        ffiQueue.async {
            guard let h = box.current() else { return }
            let raw = sessionId.withCString { sPtr in
                actionJson.withCString { aPtr in
                    Self.takeCString(mgo_mobile_send_action_json(h, sPtr, aPtr))
                }
            } ?? "{}"
            DispatchQueue.main.async {
                completion?(raw)
            }
        }
    }

    func humanTakeover(sessionId: String, completion: ((String) -> Void)? = nil) {
        let box = handleBox
        ffiQueue.async {
            guard let h = box.current() else { return }
            let raw = sessionId.withCString { sPtr in
                Self.takeCString(mgo_mobile_human_takeover_json(h, sPtr))
            } ?? "{}"
            DispatchQueue.main.async {
                completion?(raw)
            }
        }
    }

    func openSession(deviceId: String, completion: @escaping (Result<SessionViewModel, Error>) -> Void) {
        guard let url = URL(string: "\(baseUrl)/api/v2/sessions") else { return }
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try? JSONSerialization.data(withJSONObject: ["device_id": deviceId])

        URLSession.shared.dataTask(with: req) { data, resp, err in
            if let err {
                DispatchQueue.main.async { completion(.failure(err)) }
                return
            }
            guard let data,
                  let http = resp as? HTTPURLResponse,
                  (200..<300).contains(http.statusCode),
                  let view = try? JSONDecoder().decode(SessionViewModel.self, from: data)
            else {
                let body = data.flatMap { String(data: $0, encoding: .utf8) } ?? "failed to open session"
                DispatchQueue.main.async {
                    completion(.failure(NSError(domain: "mgo", code: -3, userInfo: [NSLocalizedDescriptionKey: body])))
                }
                return
            }
            DispatchQueue.main.async { completion(.success(view)) }
        }.resume()
    }

    func releaseHumanControl(sessionId: String) {
        guard let url = URL(string: "\(baseUrl)/api/v2/sessions/\(sessionId)/human/release") else { return }
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        URLSession.shared.dataTask(with: req).resume()
    }

    func closeSession(sessionId: String) {
        guard let url = URL(string: "\(baseUrl)/api/v2/sessions/\(sessionId)") else { return }
        var req = URLRequest(url: url)
        req.httpMethod = "DELETE"
        URLSession.shared.dataTask(with: req).resume()
    }

    private static func takeCString(_ ptr: UnsafeMutablePointer<CChar>?) -> String? {
        guard let ptr else { return nil }
        defer { mgo_mobile_string_free(ptr) }
        return String(cString: ptr)
    }
}

// MARK: - Live Mirror WebSocket Client (13-byte Binary Frame Header + 0ms Human Input)

enum MirrorFramePayload {
    case h264Config(Data, timestampMs: UInt64)
    case h264Keyframe(Data, timestampMs: UInt64)
    case h264Delta(Data, timestampMs: UInt64)
    case png(Data, timestampMs: UInt64)
}

final class MirrorStreamClient: ObservableObject {
    @Published private(set) var targetWidth: Int = 360
    @Published private(set) var targetHeight: Int = 640
    @Published private(set) var ownerKind: String = "idle"
    @Published private(set) var fenceEpoch: UInt64 = 1
    @Published private(set) var connected: Bool = false

    var onFrame: ((MirrorFramePayload) -> Void)?

    private var task: URLSessionWebSocketTask?
    private var active = false

    func connect(baseUrl: String, sessionId: String) {
        disconnect()
        let wsBase = baseUrl
            .replacingOccurrences(of: "https://", with: "wss://")
            .replacingOccurrences(of: "http://", with: "ws://")
        guard let url = URL(string: "\(wsBase)/ws/v2/sessions/\(sessionId)/mirror") else { return }

        let ws = URLSession.shared.webSocketTask(with: url)
        task = ws
        active = true
        ws.resume()
        DispatchQueue.main.async { self.connected = true }
        receiveNext()
    }

    func disconnect() {
        active = false
        task?.cancel(with: .goingAway, reason: nil)
        task = nil
        DispatchQueue.main.async { self.connected = false }
    }

    func sendHumanPointer(type: String, x: Int, y: Int) {
        guard active, let task else { return }
        let payload = "{\"type\":\"\(type)\",\"x\":\(x),\"y\":\(y)}"
        task.send(.string(payload)) { _ in }
    }

    private func receiveNext() {
        guard active, let task else { return }
        task.receive { [weak self] result in
            guard let self, self.active else { return }
            switch result {
            case .success(.string(let txt)):
                self.handleControlMessage(txt)
                self.receiveNext()
            case .success(.data(let data)):
                self.handleBinaryFrame(data)
                self.receiveNext()
            case .failure:
                DispatchQueue.main.async { self.connected = false }
            @unknown default:
                self.receiveNext()
            }
        }
    }

    private func handleControlMessage(_ text: String) {
        guard let data = text.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let msgType = obj["type"] as? String
        else { return }

        DispatchQueue.main.async {
            if msgType == "init" {
                if let w = obj["width"] as? Int, w > 0 { self.targetWidth = w }
                if let h = obj["height"] as? Int, h > 0 { self.targetHeight = h }
            }
            if let owner = obj["owner"] as? [String: Any], let kind = owner["kind"] as? String {
                self.ownerKind = kind
            }
            if let fence = obj["fence_epoch"] as? UInt64 {
                self.fenceEpoch = fence
            } else if let fence = obj["fence_epoch"] as? Int {
                self.fenceEpoch = UInt64(max(0, fence))
            }
        }
    }

    private func handleBinaryFrame(_ data: Data) {
        // Wire framing: [kind: u8][seq: u32 BE][timestamp_ms: u64 BE][payload...]
        guard data.count > 13 else { return }
        let kind = data[data.startIndex]
        let tsStart = data.startIndex + 5
        let tsMs: UInt64 = data[tsStart..<(tsStart + 8)].reduce(0) { ($0 << 8) | UInt64($1) }
        let payload = data.subdata(in: (data.startIndex + 13)..<data.endIndex)

        switch kind {
        case 1: onFrame?(.h264Config(payload, timestampMs: tsMs))
        case 2: onFrame?(.h264Keyframe(payload, timestampMs: tsMs))
        case 3: onFrame?(.h264Delta(payload, timestampMs: tsMs))
        case 4: onFrame?(.png(payload, timestampMs: tsMs))
        default: break
        }
    }
}
