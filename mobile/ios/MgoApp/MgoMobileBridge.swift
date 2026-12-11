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

struct PendingApprovalModel: Codable, Identifiable, Equatable {
    var id: String { pendingId }
    let pendingId: String
    let sessionId: String
    let deviceId: String
    let appId: String?
    let actionKind: String
    let payloadDigest: String
    let reason: String?
    let createdAtMs: UInt64
    let expiresAtMs: UInt64

    enum CodingKeys: String, CodingKey {
        case pendingId = "pending_id"
        case sessionId = "session_id"
        case deviceId = "device_id"
        case appId = "app_id"
        case actionKind = "action_kind"
        case payloadDigest = "payload_digest"
        case reason
        case createdAtMs = "created_at_ms"
        case expiresAtMs = "expires_at_ms"
    }

    var displayReason: String {
        if let reason, !reason.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            return reason
        }
        let shortDigest = String(payloadDigest.prefix(12))
        if let appId, !appId.isEmpty {
            return "High-risk action in \(appId) • digest \(shortDigest)…"
        }
        return "High-risk action requires human approval • digest \(shortDigest)…"
    }

    func remainingSeconds(nowMs: UInt64) -> Int {
        guard expiresAtMs > nowMs else { return 0 }
        return Int((expiresAtMs - nowMs + 999) / 1000)
    }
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

    private static let loopbackSession: URLSession = {
        let cfg = URLSessionConfiguration.ephemeral
        cfg.connectionProxyDictionary = [:]
        cfg.timeoutIntervalForRequest = 10
        cfg.timeoutIntervalForResource = 15
        return URLSession(configuration: cfg)
    }()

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
        Self.loopbackSession.dataTask(with: req).resume()
    }

    func closeSession(sessionId: String) {
        guard let url = URL(string: "\(baseUrl)/api/v2/sessions/\(sessionId)") else { return }
        var req = URLRequest(url: url)
        req.httpMethod = "DELETE"
        Self.loopbackSession.dataTask(with: req).resume()
    }

    func fetchPendingApprovals(
        sessionId: String,
        completion: @escaping (Result<[PendingApprovalModel], Error>) -> Void
    ) {
        guard !baseUrl.isEmpty,
              let encodedSid = sessionId.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed),
              let url = URL(string: "\(baseUrl)/api/v2/approvals/pending?session_id=\(encodedSid)")
        else {
            DispatchQueue.main.async { completion(.success([])) }
            return
        }
        var req = URLRequest(url: url)
        req.httpMethod = "GET"
        Self.loopbackSession.dataTask(with: req) { data, resp, err in
            if let err {
                DispatchQueue.main.async { completion(.failure(err)) }
                return
            }
            guard let data,
                  let http = resp as? HTTPURLResponse,
                  (200..<300).contains(http.statusCode)
            else {
                let status = (resp as? HTTPURLResponse)?.statusCode ?? -1
                DispatchQueue.main.async {
                    completion(.failure(NSError(
                        domain: "mgo",
                        code: status,
                        userInfo: [NSLocalizedDescriptionKey: "pending approvals HTTP \(status)"]
                    )))
                }
                return
            }
            do {
                let items = try JSONDecoder().decode([PendingApprovalModel].self, from: data)
                DispatchQueue.main.async { completion(.success(items)) }
            } catch {
                DispatchQueue.main.async { completion(.failure(error)) }
            }
        }.resume()
    }

    func approvePending(
        sessionId: String,
        pendingId: String,
        approver: String = "ios-shell",
        completion: @escaping (Result<String, Error>) -> Void
    ) {
        guard let url = URL(string: "\(baseUrl)/api/v2/sessions/\(sessionId)/human/approve") else {
            DispatchQueue.main.async {
                completion(.failure(NSError(
                    domain: "mgo",
                    code: -4,
                    userInfo: [NSLocalizedDescriptionKey: "Invalid approval endpoint URL"]
                )))
            }
            return
        }
        var req = URLRequest(url: url)
        req.httpMethod = "POST"
        req.setValue("application/json", forHTTPHeaderField: "Content-Type")
        req.httpBody = try? JSONSerialization.data(withJSONObject: [
            "pending_id": pendingId,
            "approver": approver
        ])
        Self.loopbackSession.dataTask(with: req) { data, resp, err in
            if let err {
                DispatchQueue.main.async { completion(.failure(err)) }
                return
            }
            guard let data,
                  let http = resp as? HTTPURLResponse,
                  (200..<300).contains(http.statusCode),
                  let tokenJson = String(data: data, encoding: .utf8)
            else {
                let body = data.flatMap { String(data: $0, encoding: .utf8) } ?? "approval rejected"
                DispatchQueue.main.async {
                    completion(.failure(NSError(
                        domain: "mgo",
                        code: -5,
                        userInfo: [NSLocalizedDescriptionKey: body]
                    )))
                }
                return
            }
            DispatchQueue.main.async { completion(.success(tokenJson)) }
        }.resume()
    }

    func dismissPendingApproval(pendingId: String, completion: ((Bool) -> Void)? = nil) {
        guard let url = URL(string: "\(baseUrl)/api/v2/approvals/pending/\(pendingId)") else {
            DispatchQueue.main.async { completion?(false) }
            return
        }
        var req = URLRequest(url: url)
        req.httpMethod = "DELETE"
        Self.loopbackSession.dataTask(with: req) { _, resp, _ in
            let ok = (resp as? HTTPURLResponse).map { (200..<300).contains($0.statusCode) } ?? false
            DispatchQueue.main.async { completion?(ok) }
        }.resume()
    }

    private static func takeCString(_ ptr: UnsafeMutablePointer<CChar>?) -> String? {
        guard let ptr else { return nil }
        defer { mgo_mobile_string_free(ptr) }
        return String(cString: ptr)
    }
}

// MARK: - Pending High-Risk Approval Monitor

final class PendingApprovalMonitor: ObservableObject {
    @Published private(set) var pending: [PendingApprovalModel] = []
    @Published private(set) var nowMs: UInt64 = PendingApprovalMonitor.currentEpochMs()
    @Published private(set) var busyPendingId: String? = nil
    @Published private(set) var notice: String? = nil

    private var timer: DispatchSourceTimer?
    private weak var engine: MgoMobileEngine?
    private var sessionId: String = ""
    private var generation: UInt64 = 0
    private var tickCount: UInt64 = 0

    deinit {
        // NEVER capture `self` during deinit.
        timer?.setEventHandler {}
        timer?.cancel()
        timer = nil
    }

    func start(engine: MgoMobileEngine, sessionId: String) {
        stop()
        self.engine = engine
        self.sessionId = sessionId
        self.generation &+= 1
        self.tickCount = 0
        self.nowMs = Self.currentEpochMs()
        pollNow()

        let source = DispatchSource.makeTimerSource(queue: .main)
        source.schedule(deadline: .now() + .seconds(1), repeating: .seconds(1))
        source.setEventHandler { [weak self] in
            self?.onTick()
        }
        timer = source
        source.resume()
    }

    func stop() {
        generation &+= 1
        timer?.setEventHandler {}
        timer?.cancel()
        timer = nil
        engine = nil
        sessionId = ""
        pending = []
        busyPendingId = nil
        notice = nil
    }

    func approve(_ item: PendingApprovalModel) {
        guard let engine, !sessionId.isEmpty else { return }
        let gen = generation
        busyPendingId = item.pendingId
        notice = nil
        engine.approvePending(sessionId: sessionId, pendingId: item.pendingId, approver: "ios-shell") { [weak self] result in
            guard let self, self.generation == gen else { return }
            self.busyPendingId = nil
            switch result {
            case .success:
                self.pending.removeAll { $0.pendingId == item.pendingId }
                self.notice = "Approved \(item.actionKind) • signed token issued"
                self.pollNow()
            case .failure(let err):
                self.notice = err.localizedDescription
            }
        }
    }

    func dismiss(_ item: PendingApprovalModel) {
        let gen = generation
        pending.removeAll { $0.pendingId == item.pendingId }
        engine?.dismissPendingApproval(pendingId: item.pendingId) { [weak self] _ in
            guard let self, self.generation == gen else { return }
            self.pollNow()
        }
    }

    private func onTick() {
        let now = Self.currentEpochMs()
        nowMs = now
        pending.removeAll { $0.expiresAtMs <= now }
        tickCount &+= 1
        if tickCount % 2 == 1 {
            pollNow()
        }
    }

    private func pollNow() {
        guard let engine, !sessionId.isEmpty else { return }
        let gen = generation
        engine.fetchPendingApprovals(sessionId: sessionId) { [weak self] result in
            guard let self, self.generation == gen else { return }
            if case .success(let items) = result {
                let now = Self.currentEpochMs()
                self.nowMs = now
                self.pending = items.filter { $0.expiresAtMs > now }
            }
        }
    }

    private static func currentEpochMs() -> UInt64 {
        UInt64(max(0, Date().timeIntervalSince1970 * 1000.0))
    }
}

// MARK: - Live Mirror WebSocket Client (13-byte Binary Frame Header + Bounded Reconnect + 0ms Human Input)

enum MirrorFramePayload {
    case h264Config(Data, timestampMs: UInt64)
    case h264Keyframe(Data, timestampMs: UInt64)
    case h264Delta(Data, timestampMs: UInt64)
    case png(Data, timestampMs: UInt64)
}

private final class MirrorWebSocketDelegate: NSObject, URLSessionWebSocketDelegate {
    weak var owner: MirrorStreamClient?
    let generation: UInt64

    init(owner: MirrorStreamClient, generation: UInt64) {
        self.owner = owner
        self.generation = generation
    }

    func urlSession(
        _ session: URLSession,
        webSocketTask: URLSessionWebSocketTask,
        didOpenWithProtocol protocol: String?
    ) {
        owner?.handleSocketOpened(generation: generation)
    }

    func urlSession(
        _ session: URLSession,
        webSocketTask: URLSessionWebSocketTask,
        didCloseWith closeCode: URLSessionWebSocketTask.CloseCode,
        reason: Data?
    ) {
        let reasonText = reason.flatMap { String(data: $0, encoding: .utf8) } ?? ""
        owner?.handleSocketClosed(
            generation: generation,
            closeCode: closeCode.rawValue,
            reason: reasonText
        )
    }

    func urlSession(
        _ session: URLSession,
        task: URLSessionTask,
        didCompleteWithError error: Error?
    ) {
        let statusCode = (task.response as? HTTPURLResponse)?.statusCode
        let errText = error?.localizedDescription ?? ""
        owner?.handleSocketCompleted(
            generation: generation,
            httpStatus: statusCode,
            errorDescription: errText
        )
    }
}

/// Synchronized connection state owned by `MirrorStreamClient` so `deinit` can tear down
/// timers, tasks, and URLSession synchronously without capturing `self`.
private final class MirrorStreamStateBox {
    private let lock = NSLock()
    private var active = false
    private var generation: UInt64 = 0
    private var baseUrl: String = ""
    private var sessionId: String = ""
    private var backoffIndex: Int = 0
    private var attemptDisconnected: Bool = false
    private var urlSession: URLSession?
    private var task: URLSessionWebSocketTask?
    private var reconnectWorkItem: DispatchWorkItem?

    func beginSession(baseUrl: String, sessionId: String) -> UInt64 {
        let (oldSession, oldTask, oldWork, newGen): (URLSession?, URLSessionWebSocketTask?, DispatchWorkItem?, UInt64) = {
            lock.lock()
            defer { lock.unlock() }
            let s = urlSession
            let t = task
            let w = reconnectWorkItem
            urlSession = nil
            task = nil
            reconnectWorkItem = nil
            generation &+= 1
            active = true
            self.baseUrl = baseUrl
            self.sessionId = sessionId
            backoffIndex = 0
            attemptDisconnected = false
            return (s, t, w, generation)
        }()
        oldWork?.cancel()
        oldTask?.cancel(with: .goingAway, reason: nil)
        oldSession?.invalidateAndCancel()
        return newGen
    }

    func attachSocket(generation gen: UInt64, session: URLSession, task newTask: URLSessionWebSocketTask) -> Bool {
        var staleSession: URLSession?
        var staleTask: URLSessionWebSocketTask?
        let accepted: Bool = {
            lock.lock()
            defer { lock.unlock() }
            guard active, generation == gen else { return false }
            staleSession = urlSession
            staleTask = task
            urlSession = session
            task = newTask
            attemptDisconnected = false
            return true
        }()
        if accepted {
            staleTask?.cancel(with: .goingAway, reason: nil)
            staleSession?.invalidateAndCancel()
        } else {
            newTask.cancel(with: .goingAway, reason: nil)
            session.invalidateAndCancel()
        }
        return accepted
    }

    func resetBackoff(ifGeneration gen: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard active, generation == gen else { return false }
        backoffIndex = 0
        return true
    }

    func activeTask() -> URLSessionWebSocketTask? {
        lock.lock()
        defer { lock.unlock() }
        guard active else { return nil }
        return task
    }

    func isActive(generation gen: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return active && generation == gen
    }

    enum DisconnectPlan {
        case ignore
        case terminal
        case retry(delayMs: UInt64, nextGeneration: UInt64, baseUrl: String, sessionId: String)
    }

    func planDisconnect(
        generation gen: UInt64,
        terminal: Bool,
        backoffScheduleMs: [UInt64]
    ) -> DisconnectPlan {
        var oldSession: URLSession?
        var oldTask: URLSessionWebSocketTask?
        var oldWork: DispatchWorkItem?
        let plan: DisconnectPlan = {
            lock.lock()
            defer { lock.unlock() }
            guard active, generation == gen, !attemptDisconnected else {
                return .ignore
            }
            attemptDisconnected = true
            oldSession = urlSession
            oldTask = task
            oldWork = reconnectWorkItem
            urlSession = nil
            task = nil
            reconnectWorkItem = nil

            if terminal {
                active = false
                generation &+= 1
                return .terminal
            }

            let idx = min(backoffIndex, max(0, backoffScheduleMs.count - 1))
            let delay = backoffScheduleMs[idx]
            if backoffIndex + 1 < backoffScheduleMs.count {
                backoffIndex += 1
            }
            generation &+= 1
            return .retry(
                delayMs: delay,
                nextGeneration: generation,
                baseUrl: baseUrl,
                sessionId: sessionId
            )
        }()
        oldWork?.cancel()
        oldTask?.cancel(with: .goingAway, reason: nil)
        oldSession?.invalidateAndCancel()
        return plan
    }

    func storeReconnectWork(_ work: DispatchWorkItem, forGeneration gen: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard active, generation == gen else { return false }
        reconnectWorkItem?.cancel()
        reconnectWorkItem = work
        return true
    }

    func stopAll() {
        let (oldSession, oldTask, oldWork): (URLSession?, URLSessionWebSocketTask?, DispatchWorkItem?) = {
            lock.lock()
            defer { lock.unlock() }
            active = false
            generation &+= 1
            attemptDisconnected = true
            let s = urlSession
            let t = task
            let w = reconnectWorkItem
            urlSession = nil
            task = nil
            reconnectWorkItem = nil
            return (s, t, w)
        }()
        oldWork?.cancel()
        oldTask?.cancel(with: .goingAway, reason: nil)
        oldSession?.invalidateAndCancel()
    }

    deinit {
        stopAll()
    }
}

final class MirrorStreamClient: ObservableObject {
    /// Bounded exponential backoff: 500ms -> 1s -> 2s -> 4s -> 5s.
    static let reconnectBackoffMs: [UInt64] = [500, 1_000, 2_000, 4_000, 5_000]

    @Published private(set) var targetWidth: Int = 360
    @Published private(set) var targetHeight: Int = 640
    @Published private(set) var ownerKind: String = "idle"
    @Published private(set) var fenceEpoch: UInt64 = 1
    @Published private(set) var connected: Bool = false
    @Published private(set) var reconnecting: Bool = false
    @Published private(set) var terminalReason: String? = nil

    var onFrame: ((MirrorFramePayload) -> Void)?

    private let stateBox = MirrorStreamStateBox()
    private let reconnectQueue = DispatchQueue(label: "dev.mgo.mobile.ws.reconnect", qos: .userInitiated)

    deinit {
        // Zero `self` capture, zero retain cycles, synchronous cleanup.
        stateBox.stopAll()
    }

    func connect(baseUrl: String, sessionId: String) {
        let gen = stateBox.beginSession(baseUrl: baseUrl, sessionId: sessionId)
        DispatchQueue.main.async { [weak self] in
            self?.connected = false
            self?.reconnecting = false
            self?.terminalReason = nil
        }
        openSocket(baseUrl: baseUrl, sessionId: sessionId, generation: gen)
    }

    func disconnect() {
        stateBox.stopAll()
        DispatchQueue.main.async { [weak self] in
            self?.connected = false
            self?.reconnecting = false
        }
    }

    func sendHumanPointer(type: String, x: Int, y: Int) {
        guard let task = stateBox.activeTask() else { return }
        let payload = "{\"type\":\"\(type)\",\"x\":\(x),\"y\":\(y)}"
        task.send(.string(payload)) { _ in }
    }

    private func openSocket(baseUrl: String, sessionId: String, generation: UInt64) {
        let wsBase = baseUrl
            .replacingOccurrences(of: "https://", with: "wss://")
            .replacingOccurrences(of: "http://", with: "ws://")
        guard let url = URL(string: "\(wsBase)/ws/v2/sessions/\(sessionId)/mirror") else {
            triggerDisconnect(generation: generation, terminalReason: "Invalid mirror URL")
            return
        }

        let cfg = URLSessionConfiguration.ephemeral
        cfg.connectionProxyDictionary = [:]
        let delegate = MirrorWebSocketDelegate(owner: self, generation: generation)
        let session = URLSession(configuration: cfg, delegate: delegate, delegateQueue: nil)
        let ws = session.webSocketTask(with: url)
        ws.maximumMessageSize = 16 * 1024 * 1024

        guard stateBox.attachSocket(generation: generation, session: session, task: ws) else {
            return
        }
        ws.resume()
        receiveNext(task: ws, generation: generation)
    }

    fileprivate func handleSocketOpened(generation: UInt64) {
        guard stateBox.resetBackoff(ifGeneration: generation) else { return }
        DispatchQueue.main.async { [weak self] in
            self?.connected = true
            self?.reconnecting = false
            self?.terminalReason = nil
        }
    }

    fileprivate func handleSocketClosed(generation: UInt64, closeCode: Int, reason: String) {
        let terminal = Self.classifyTerminalReason(httpStatus: nil, closeCode: closeCode, text: reason)
        triggerDisconnect(generation: generation, terminalReason: terminal)
    }

    fileprivate func handleSocketCompleted(generation: UInt64, httpStatus: Int?, errorDescription: String) {
        let terminal = Self.classifyTerminalReason(httpStatus: httpStatus, closeCode: nil, text: errorDescription)
        triggerDisconnect(generation: generation, terminalReason: terminal)
    }

    private func receiveNext(task: URLSessionWebSocketTask, generation: UInt64) {
        guard stateBox.isActive(generation: generation) else { return }
        task.receive { [weak self] result in
            guard let self, self.stateBox.isActive(generation: generation) else { return }
            switch result {
            case .success(.string(let txt)):
                if self.handleControlMessage(txt, generation: generation) {
                    self.receiveNext(task: task, generation: generation)
                }
            case .success(.data(let data)):
                self.handleBinaryFrame(data)
                self.receiveNext(task: task, generation: generation)
            case .failure(let err):
                let status = (task.response as? HTTPURLResponse)?.statusCode
                let closeReason = task.closeReason.flatMap { String(data: $0, encoding: .utf8) } ?? ""
                let combined = "\(closeReason) \(err.localizedDescription)"
                let terminal = Self.classifyTerminalReason(
                    httpStatus: status,
                    closeCode: task.closeCode.rawValue,
                    text: combined
                )
                self.triggerDisconnect(generation: generation, terminalReason: terminal)
            @unknown default:
                self.receiveNext(task: task, generation: generation)
            }
        }
    }

    private func triggerDisconnect(generation: UInt64, terminalReason reason: String?) {
        let plan = stateBox.planDisconnect(
            generation: generation,
            terminal: reason != nil,
            backoffScheduleMs: Self.reconnectBackoffMs
        )
        switch plan {
        case .ignore:
            return
        case .terminal:
            DispatchQueue.main.async { [weak self] in
                self?.connected = false
                self?.reconnecting = false
                self?.terminalReason = reason ?? "PEER_REVOKED"
            }
        case .retry(let delayMs, let nextGen, let baseUrl, let sessionId):
            DispatchQueue.main.async { [weak self] in
                self?.connected = false
                self?.reconnecting = true
            }
            let work = DispatchWorkItem { [weak self] in
                guard let self, self.stateBox.isActive(generation: nextGen) else { return }
                self.openSocket(baseUrl: baseUrl, sessionId: sessionId, generation: nextGen)
            }
            if stateBox.storeReconnectWork(work, forGeneration: nextGen) {
                reconnectQueue.asyncAfter(
                    deadline: .now() + .milliseconds(Int(delayMs)),
                    execute: work
                )
            }
        }
    }

    private static func classifyTerminalReason(
        httpStatus: Int?,
        closeCode: Int?,
        text: String
    ) -> String? {
        if let httpStatus {
            if httpStatus == 403 { return "PEER_REVOKED (HTTP 403)" }
            if httpStatus == 404 { return "Session closed (HTTP 404)" }
        }
        if let closeCode, closeCode == 4003 {
            return "PEER_REVOKED"
        }
        let upper = text.uppercased()
        if upper.contains("PEER_REVOKED") {
            return "PEER_REVOKED"
        }
        if upper.contains("HTTP 403") || upper.contains("STATUS 403") || upper.contains("FORBIDDEN") {
            return "PEER_REVOKED (403)"
        }
        return nil
    }

    /// Returns `false` if a terminal revocation frame was received and reading must halt.
    private func handleControlMessage(_ text: String, generation: UInt64) -> Bool {
        if text.uppercased().contains("PEER_REVOKED") {
            triggerDisconnect(generation: generation, terminalReason: "PEER_REVOKED")
            return false
        }
        guard let data = text.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let msgType = obj["type"] as? String
        else { return true }

        if msgType == "init" {
            _ = stateBox.resetBackoff(ifGeneration: generation)
        }

        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            if msgType == "init" {
                self.connected = true
                self.reconnecting = false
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
        return true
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
