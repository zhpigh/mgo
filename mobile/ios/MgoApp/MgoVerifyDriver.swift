// SPDX-License-Identifier: Apache-2.0
//
// Opt-in on-device real-hardware verification driver for Direction C2 (iPhone -> iPhone)
// and Direction D / D13 (iPhone -> Mac). Activates ONLY when `MGO_IOS_VERIFY_MODE` is
// passed via `xcrun devicectl device process launch -e ... --console`; normal interactive
// MgoApp launches are completely unaffected.

import Foundation
import UIKit
import Darwin

final class MgoVerifyDriver {
    static let shared = MgoVerifyDriver()

    private let directSession: URLSession = {
        let cfg = URLSessionConfiguration.ephemeral
        cfg.connectionProxyDictionary = [:]
        cfg.timeoutIntervalForRequest = 25
        cfg.timeoutIntervalForResource = 30
        return URLSession(configuration: cfg)
    }()

    private init() {}

    static var requestedMode: String? {
        guard let raw = ProcessInfo.processInfo.environment["MGO_IOS_VERIFY_MODE"]?
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased(),
              !raw.isEmpty
        else {
            return nil
        }
        return raw
    }

    func runIfRequested() {
        guard let mode = Self.requestedMode else { return }
        DispatchQueue.global(qos: .userInitiated).async {
            let result: [String: Any]
            switch mode {
            case "c2":
                result = self.runC2()
            case "d2":
                result = self.runD2()
            case "d2_calc":
                result = self.runD2Calc()
            case "d22":
                result = self.runD22()
            case "d20_target":
                result = self.runD20Target()
            default:
                result = [
                    "passed": false,
                    "mode": mode,
                    "error": "Unknown MGO_IOS_VERIFY_MODE: \(mode)",
                ]
            }
            self.emitResultAndExit(result)
        }
    }

    // MARK: - Direction C2 (iPhone -> iPhone Real Self-Control)

    private func runC2() -> [String: Any] {
        var bgTask: UIBackgroundTaskIdentifier = .invalid
        DispatchQueue.main.sync {
            bgTask = UIApplication.shared.beginBackgroundTask(withName: "mgo-c2-verify") {
                if bgTask != .invalid {
                    UIApplication.shared.endBackgroundTask(bgTask)
                    bgTask = .invalid
                }
            }
        }
        defer {
            DispatchQueue.main.sync {
                if bgTask != .invalid {
                    UIApplication.shared.endBackgroundTask(bgTask)
                    bgTask = .invalid
                }
            }
        }

        let env = ProcessInfo.processInfo.environment
        let iosSelfUrl = env["MGO_IOS_SELF_URL"] ?? "http://127.0.0.1:8187"
        let peerBindAddr = env["MGO_C2_PEER_BIND"]
        let nodeId = env["MGO_C2_NODE_ID"] ?? "iphone-c2-real"
        let deviceName = DispatchQueue.main.sync { UIDevice.current.name }
        let systemVersion = DispatchQueue.main.sync { UIDevice.current.systemVersion }
        let auditPath = (NSTemporaryDirectory() as NSString)
            .appendingPathComponent("mgo-c2-audit-\(UUID().uuidString).jsonl")
        defer { try? FileManager.default.removeItem(atPath: auditPath) }

        var cfg: [String: Any] = [
            "bind_addr": "127.0.0.1:0",
            "mock": false,
            "node_id": nodeId,
            "node_name": deviceName,
            "platform": "ios",
            "ios_self_url": iosSelfUrl,
            "enable_lan_discovery": false,
            "audit_path": auditPath,
        ]
        if let pb = peerBindAddr, !pb.isEmpty {
            cfg["peer_bind_addr"] = pb
        }

        guard let handle = startFfi(cfg: cfg) else {
            return [
                "passed": false,
                "mode": "c2",
                "error": "mgo_mobile_start returned NULL",
            ]
        }
        defer { mgo_mobile_stop(handle) }

        guard let baseUrl = takeCString(mgo_mobile_base_url(handle)), !baseUrl.isEmpty else {
            return [
                "passed": false,
                "mode": "c2",
                "error": "mgo_mobile_base_url returned NULL/empty",
            ]
        }

        // 1. Discover mobile-self:ios via C-ABI FFI
        let discT0 = nowMs()
        guard let discRaw = takeCString(mgo_mobile_discover_peers_json(handle)),
              let discJson = parseJsonDict(discRaw),
              (discJson["ok"] as? Bool) == true
        else {
            return [
                "passed": false,
                "mode": "c2",
                "error": "mgo_mobile_discover_peers_json failed",
            ]
        }
        let discRttMs = nowMs() - discT0
        let devices = (discJson["devices"] as? [[String: Any]]) ?? []
        guard let iosDev = devices.first(where: { ($0["id"] as? String) == "mobile-self:ios" }) else {
            return [
                "passed": false,
                "mode": "c2",
                "base_url": baseUrl,
                "devices_seen": devices,
                "error": "mobile-self:ios not discovered",
            ]
        }
        guard (iosDev["state"] as? String) == "ready",
              (iosDev["is_mock"] as? Bool) == false
        else {
            return [
                "passed": false,
                "mode": "c2",
                "device": iosDev,
                "error": "mobile-self:ios is not ready or is_mock != false (is MgoRunnerServer active on 127.0.0.1:8187?)",
            ]
        }

        // 2. Open session over local loopback REST API
        let (openCode, openJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions",
            body: ["device_id": "mobile-self:ios"]
        )
        guard (200..<300).contains(openCode),
              let sessionId = openJson?["session_id"] as? String,
              (openJson?["is_mock"] as? Bool) == false
        else {
            return [
                "passed": false,
                "mode": "c2",
                "error": "open session failed (HTTP \(openCode)): \(String(describing: openJson))",
            ]
        }
        defer {
            _ = httpJson(method: "DELETE", url: "\(baseUrl)/api/v2/sessions/\(sessionId)", body: nil)
        }

        // 3. Live mirror WebSocket check (PNG frames over loopback)
        let wsProbe = WsMirrorProbe(baseUrl: baseUrl, sessionId: sessionId)
        wsProbe.connect()
        let wsInitial = wsProbe.waitForFrames(minFrames: 2, timeoutSec: 8.0)
        wsProbe.disconnect()

        // 4. Observe genuine live screen frame (1170x2532, honest timestamp, UI tree)
        let obsT0 = nowMs()
        let (obsCode, obsJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/observe",
            body: nil
        )
        let obsRttMs = nowMs() - obsT0
        guard obsCode == 200,
              let obs = obsJson,
              (obs["is_mock"] as? Bool) == false,
              let obsW = obs["width"] as? Int,
              let obsH = obs["height"] as? Int,
              let obsTs = obs["captured_at_ms"] as? UInt64,
              let pngB64 = obs["png_base64"] as? String,
              !pngB64.isEmpty
        else {
            return [
                "passed": false,
                "mode": "c2",
                "error": "observe failed (HTTP \(obsCode))",
            ]
        }
        let obsNodesCount = (obs["ui_nodes"] as? [[String: Any]])?.count ?? 0

        // 5. Acquire AI lease
        let (acqCode, acqJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/ai/acquire",
            body: ["actor": "ios-c2-self-verifier"]
        )
        guard acqCode == 200,
              let acq = acqJson,
              let ownerObj = acq["owner"] as? [String: Any],
              let leaseId = ownerObj["lease_id"] as? String,
              let fenceEpoch = acq["fence_epoch"] as? Int
        else {
            return [
                "passed": false,
                "mode": "c2",
                "error": "ai/acquire failed (HTTP \(acqCode)): \(String(describing: acqJson))",
            ]
        }

        // 6. Execute LaunchApp(com.apple.Preferences) via C-ABI mgo_mobile_send_action_json
        let launchOpId = UUID().uuidString.lowercased()
        let launchReq: [String: Any] = [
            "lease_id": leaseId,
            "expected_fence_epoch": fenceEpoch,
            "operation_id": launchOpId,
            "action": [
                "kind": "launch_app",
                "app_id": "com.apple.Preferences",
            ],
        ]
        let launchT0 = nowMs()
        let launchFfi = ffiSendAction(handle: handle, sessionId: sessionId, payload: launchReq)
        let launchRttMs = nowMs() - launchT0

        // Replay identical operation_id to prove idempotency deduplication
        let launchDupFfi = ffiSendAction(handle: handle, sessionId: sessionId, payload: launchReq)

        // Allow Settings UI to settle briefly, capture in-Settings observe metadata
        Thread.sleep(forTimeInterval: 0.4)
        let (obsPrefsCode, obsPrefsJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/observe",
            body: nil
        )
        let obsPrefsNodes = (obsPrefsJson?["ui_nodes"] as? [[String: Any]])?.count ?? 0
        let includeSettingsPng = env["MGO_C2_INCLUDE_SETTINGS_PNG"] == "1"
        let obsPrefsPngB64 = includeSettingsPng ? (obsPrefsJson?["png_base64"] as? String) : nil

        // 7. Return cleanly to Home Screen via C-ABI shorthand Action JSON
        let homeT0 = nowMs()
        let homeFfi = ffiSendAction(handle: handle, sessionId: sessionId, payload: ["kind": "home"])
        let homeRttMs = nowMs() - homeT0

        // 8. Prove 0ms human preemption via C-ABI mgo_mobile_human_takeover_json
        let takeT0 = nowMs()
        let takeRaw = sessionId.withCString { sPtr in
            takeCString(mgo_mobile_human_takeover_json(handle, sPtr))
        }
        let takeRttMs = nowMs() - takeT0
        let takeJson = takeRaw.flatMap { parseJsonDict($0) }

        // Immediately send AI action under now-preempted lease -> MUST fail with 409 HUMAN_CONTROL_ACTIVE
        let blkT0 = nowMs()
        let (blkCode, blkJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/ai/action",
            body: [
                "lease_id": leaseId,
                "expected_fence_epoch": fenceEpoch,
                "operation_id": UUID().uuidString.lowercased(),
                "action": ["kind": "home"],
            ]
        )
        let blkRttMs = nowMs() - blkT0

        // Also verify C-ABI shorthand action fails closed with HUMAN_CONTROL_ACTIVE
        let blkFfi = ffiSendAction(handle: handle, sessionId: sessionId, payload: ["kind": "home"])

        // 9. Release human control and verify AI lease can be restored
        let (relCode, relJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/human/release",
            body: nil
        )
        let (reacqCode, reacqJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/ai/acquire",
            body: ["actor": "ios-c2-post-release"]
        )
        var postReleaseHomeOk = false
        var postReleaseHomeStatus = ""
        if reacqCode == 200,
           let reacqOwner = reacqJson?["owner"] as? [String: Any],
           let newLease = reacqOwner["lease_id"] as? String,
           let newFence = reacqJson?["fence_epoch"] as? Int
        {
            let res = ffiSendAction(
                handle: handle,
                sessionId: sessionId,
                payload: [
                    "lease_id": newLease,
                    "expected_fence_epoch": newFence,
                    "operation_id": UUID().uuidString.lowercased(),
                    "action": ["kind": "home"],
                ]
            )
            let outcome = (res?["response"] as? [String: Any])?["outcome"] as? [String: Any]
            postReleaseHomeStatus = (outcome?["status"] as? String) ?? ""
            postReleaseHomeOk = (res?["ok"] as? Bool) == true && postReleaseHomeStatus == "sent"
        }

        // 10. Audit completeness check (REST API + real on-device JSONL file)
        let (auditCode, auditJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/audit?limit=200",
            body: nil
        )
        let auditEntries = (auditJson?["entries"] as? [[String: Any]]) ?? []
        let auditCoverageComplete = (auditJson?["coverage_complete"] as? Bool) == true
        let auditGaps = (auditJson?["gaps"] as? [Any]) ?? []
        let auditTotal = (auditJson?["total_entries"] as? Int) ?? 0
        let allAuditNonMock = !auditEntries.isEmpty && auditEntries.allSatisfy { ($0["is_mock"] as? Bool) == false }

        let jsonlText = (try? String(contentsOfFile: auditPath, encoding: .utf8)) ?? ""
        let jsonlLines = jsonlText.split(separator: "\n").filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty }
        let jsonlValid = !jsonlLines.isEmpty && jsonlLines.count == auditTotal
        let jsonlHasNoPng = !jsonlText.contains("iVBORw0KGgo")

        let launchResp = launchFfi?["response"] as? [String: Any]
        let launchOutcome = launchResp?["outcome"] as? [String: Any]
        let launchStatus = (launchOutcome?["status"] as? String) ?? ""
        let launchEffect = (launchOutcome?["verified_effect"] as? String) ?? ""
        let launchDedup = (launchResp?["deduplicated"] as? Bool) ?? true

        let launchDupResp = launchDupFfi?["response"] as? [String: Any]
        let launchDupDedup = (launchDupResp?["deduplicated"] as? Bool) ?? false

        let homeResp = homeFfi?["response"] as? [String: Any]
        let homeOutcome = homeResp?["outcome"] as? [String: Any]
        let homeStatus = (homeOutcome?["status"] as? String) ?? ""
        let homeEffect = (homeOutcome?["verified_effect"] as? String) ?? ""

        let takeOwnerKind = ((takeJson?["session"] as? [String: Any])?["owner"] as? [String: Any])?["kind"] as? String
        let blkCodeStr = (blkJson?["code"] as? String) ?? ""
        let blkFfiCode = (blkFfi?["code"] as? String) ?? ""
        let relOwnerKind = (relJson?["owner"] as? [String: Any])?["kind"] as? String

        let passed = (launchStatus == "sent" && launchEffect == "confirmed" && !launchDedup)
            && launchDupDedup
            && (homeStatus == "sent" && homeEffect == "confirmed")
            && (takeOwnerKind == "human")
            && (blkCode == 409 && blkCodeStr == "HUMAN_CONTROL_ACTIVE")
            && (blkFfiCode == "HUMAN_CONTROL_ACTIVE")
            && (relCode == 200 && relOwnerKind == "idle")
            && postReleaseHomeOk
            && (auditCode == 200 && auditCoverageComplete && auditGaps.isEmpty && allAuditNonMock && jsonlValid && jsonlHasNoPng)
            && ((wsInitial["frames_received"] as? Int) ?? 0) >= 2

        return [
            "passed": passed,
            "mode": "c2",
            "is_mock": false,
            "device_name": deviceName,
            "ios_version": systemVersion,
            "base_url": baseUrl,
            "discover_rtt_ms": discRttMs,
            "device": iosDev,
            "session_id": sessionId,
            "mirror_ws": wsInitial,
            "observe_initial": [
                "width": obsW,
                "height": obsH,
                "captured_at_ms": obsTs,
                "png_base64_len": pngB64.count,
                "ui_nodes": obsNodesCount,
                "rtt_ms": obsRttMs,
                "is_mock": false,
            ],
            "launch_preferences": [
                "rtt_ms": launchRttMs,
                "status": launchStatus,
                "verified_effect": launchEffect,
                "evidence": launchOutcome?["evidence"] ?? NSNull(),
                "deduplicated": launchDedup,
                "replay_deduplicated": launchDupDedup,
                "in_preferences_observe_http": obsPrefsCode,
                "in_preferences_ui_nodes": obsPrefsNodes,
                "in_preferences_png_base64": obsPrefsPngB64 ?? NSNull(),
            ],
            "return_home": [
                "rtt_ms": homeRttMs,
                "status": homeStatus,
                "verified_effect": homeEffect,
                "evidence": homeOutcome?["evidence"] ?? NSNull(),
            ],
            "preemption": [
                "takeover_rtt_ms": takeRttMs,
                "takeover_owner": takeOwnerKind ?? "",
                "takeover_fence": (takeJson?["session"] as? [String: Any])?["fence_epoch"] ?? 0,
                "blocked_http_status": blkCode,
                "blocked_code": blkCodeStr,
                "blocked_rtt_ms": blkRttMs,
                "blocked_ffi_code": blkFfiCode,
                "release_http_status": relCode,
                "release_owner": relOwnerKind ?? "",
                "reacquire_http_status": reacqCode,
                "post_release_home_ok": postReleaseHomeOk,
                "post_release_home_status": postReleaseHomeStatus,
            ],
            "audit": [
                "total_entries": auditTotal,
                "coverage_complete": auditCoverageComplete,
                "gaps_count": auditGaps.count,
                "all_is_mock_false": allAuditNonMock,
                "jsonl_lines": jsonlLines.count,
                "jsonl_matches_api": jsonlValid,
                "jsonl_no_png_leak": jsonlHasNoPng,
            ],
        ]
    }

    // MARK: - Direction D / D13 (iPhone -> Mac Real Cross-Device Bidirectional Control)

    private func runD2() -> [String: Any] {
        let env = ProcessInfo.processInfo.environment
        guard let macPeerUrl = env["MGO_D2_MAC_PEER_URL"], !macPeerUrl.isEmpty,
              let coordUrl = env["MGO_D2_COORD_URL"], !coordUrl.isEmpty,
              let macNodeId = env["MGO_D2_MAC_NODE_ID"], !macNodeId.isEmpty,
              let pairingId = env["MGO_D2_PAIRING_ID"], !pairingId.isEmpty,
              let pairingCode = env["MGO_D2_PAIRING_CODE"], !pairingCode.isEmpty,
              let macX25519Pub = env["MGO_D2_MAC_X25519_PUB"], !macX25519Pub.isEmpty,
              let cx = Int(env["MGO_D2_SCRATCH_CX"] ?? ""),
              let cy = Int(env["MGO_D2_SCRATCH_CY"] ?? "")
        else {
            return [
                "passed": false,
                "mode": "d2",
                "error": "Missing required MGO_D2_* environment variables",
            ]
        }
        let macNodeName = env["MGO_D2_MAC_NODE_NAME"] ?? "Mac-D2-Target"
        let iphoneNodeId = env["MGO_D2_IPHONE_NODE_ID"] ?? "iphone-d2-ctrl"
        let deviceName = DispatchQueue.main.sync { UIDevice.current.name }
        let systemVersion = DispatchQueue.main.sync { UIDevice.current.systemVersion }
        let auditPath = (NSTemporaryDirectory() as NSString)
            .appendingPathComponent("mgo-d2-audit-\(UUID().uuidString).jsonl")
        defer { try? FileManager.default.removeItem(atPath: auditPath) }

        let cfg: [String: Any] = [
            "bind_addr": "127.0.0.1:0",
            "mock": false,
            "node_id": iphoneNodeId,
            "node_name": deviceName,
            "platform": "ios",
            "enable_lan_discovery": true,
            "audit_path": auditPath,
        ]

        guard let handle = startFfi(cfg: cfg) else {
            return [
                "passed": false,
                "mode": "d2",
                "error": "mgo_mobile_start returned NULL",
            ]
        }
        defer { mgo_mobile_stop(handle) }

        guard let baseUrl = takeCString(mgo_mobile_base_url(handle)), !baseUrl.isEmpty else {
            return [
                "passed": false,
                "mode": "d2",
                "error": "mgo_mobile_base_url returned NULL/empty",
            ]
        }

        // 1. Wait briefly to observe Ed25519 UDP LAN multicast discovery beacon from Mac
        var lanBeaconDiscovered = false
        var discoveredPeers: [[String: Any]] = []
        let lanWaitStart = nowMs()
        for _ in 0..<16 {
            if let raw = takeCString(mgo_mobile_discover_peers_json(handle)),
               let snap = parseJsonDict(raw),
               let peers = snap["discovered_peers"] as? [[String: Any]]
            {
                discoveredPeers = peers
                if peers.contains(where: { ($0["node_id"] as? String) == macNodeId }) {
                    lanBeaconDiscovered = true
                    break
                }
            }
            Thread.sleep(forTimeInterval: 0.25)
        }
        let lanWaitMs = nowMs() - lanWaitStart

        // 2. Mutual-consent 6-digit X25519 pairing via C-ABI mgo_mobile_pair_confirm_json
        let pairPayloadObj: [String: Any] = [
            "pairing_id": pairingId,
            "code": pairingCode,
            "ephemeral_x25519_pubkey_hex": macX25519Pub,
            "peer_id": macNodeId,
            "peer_name": macNodeName,
            "platform": "macos",
            "authorize_local": true,
        ]
        guard let pairPayloadData = try? JSONSerialization.data(withJSONObject: pairPayloadObj),
              let pairPayloadStr = String(data: pairPayloadData, encoding: .utf8)
        else {
            return ["passed": false, "mode": "d2", "error": "failed to encode pair payload"]
        }

        let pairT0 = nowMs()
        let pairRaw = macPeerUrl.withCString { uPtr in
            pairPayloadStr.withCString { cPtr in
                takeCString(mgo_mobile_pair_confirm_json(handle, uPtr, cPtr))
            }
        }
        let pairRttMs = nowMs() - pairT0
        let parsedPair = pairRaw.flatMap { parseJsonDict($0) }
        guard let pairJson = parsedPair,
              (pairJson["ok"] as? Bool) == true
        else {
            let diag = diagnoseLanConnectivity(urlString: macPeerUrl)
            return [
                "passed": false,
                "mode": "d2",
                "lan_beacon_discovered": lanBeaconDiscovered,
                "discovered_peers_count": discoveredPeers.count,
                "pair_rtt_ms": pairRttMs,
                "pair_response": parsedPair ?? ["raw": pairRaw ?? "nil"],
                "lan_diagnostics": diag,
                "error": "mgo_mobile_pair_confirm_json failed (possible iOS Local Network permission block or LAN connectivity error)",
            ]
        }
        let remotePeerStateAfterPair = (pairJson["remote_peer"] as? [String: Any])?["state"] as? String ?? ""

        // 3. Discover remote Mac device over authenticated peer channel
        let discT0 = nowMs()
        let discRaw = takeCString(mgo_mobile_discover_peers_json(handle))
        let discRttMs = nowMs() - discT0
        let discJson = discRaw.flatMap { parseJsonDict($0) }
        let devices = (discJson?["devices"] as? [[String: Any]]) ?? []
        let expectedRemoteId = "remote:\(macNodeId):desktop:macos-local"
        guard let macDev = devices.first(where: { ($0["id"] as? String) == expectedRemoteId }) else {
            return [
                "passed": false,
                "mode": "d2",
                "pair_response": pairJson,
                "devices_seen": devices,
                "error": "remote Mac device \(expectedRemoteId) not discovered after pairing",
            ]
        }

        // 4. Open session & acquire AI lease on iPhone for the remote Mac device
        let (openCode, openJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions",
            body: ["device_id": expectedRemoteId]
        )
        guard (200..<300).contains(openCode),
              let sessionId = openJson?["session_id"] as? String
        else {
            return [
                "passed": false,
                "mode": "d2",
                "error": "open remote session failed (HTTP \(openCode)): \(String(describing: openJson))",
            ]
        }
        defer {
            _ = httpJson(method: "DELETE", url: "\(baseUrl)/api/v2/sessions/\(sessionId)", body: nil)
        }

        let (acqCode, acqJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/ai/acquire",
            body: ["actor": "iphone-d2-ai"]
        )
        guard acqCode == 200,
              let ownerObj = acqJson?["owner"] as? [String: Any],
              let leaseId = ownerObj["lease_id"] as? String,
              let fenceEpoch = acqJson?["fence_epoch"] as? Int
        else {
            return [
                "passed": false,
                "mode": "d2",
                "error": "ai/acquire failed (HTTP \(acqCode))",
            ]
        }

        // 5. PROVE PairedUnauth FAILS CLOSED across ALL 4 surfaces (observe, stream, action, audit)!
        let (unauthObsCode, unauthObsJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/observe",
            body: nil
        )
        let unauthObsErrCode = (unauthObsJson?["code"] as? String) ?? ""

        let unauthWs = WsMirrorProbe(baseUrl: baseUrl, sessionId: sessionId)
        unauthWs.connect()
        let unauthWsRes = unauthWs.waitForCloseOrFrame(timeoutSec: 3.0)
        unauthWs.disconnect()

        let unauthActFfi = ffiSendAction(
            handle: handle,
            sessionId: sessionId,
            payload: [
                "lease_id": leaseId,
                "expected_fence_epoch": fenceEpoch,
                "operation_id": UUID().uuidString.lowercased(),
                "action": ["kind": "tap", "x": cx, "y": cy],
            ]
        )
        let unauthActStatus = (unauthActFfi?["status"] as? Int) ?? 0
        let unauthActCode = (unauthActFfi?["code"] as? String) ?? ""

        let (unauthAuditCode, unauthAuditJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/peer/peers/\(macNodeId)/audit?limit=20",
            body: nil
        )
        let unauthAuditErrCode = (unauthAuditJson?["code"] as? String) ?? ""

        // 6. Ask Mac coordinator to explicitly AUTHORIZE the iPhone peer (observe + control)
        let (authCoordCode, authCoordJson) = httpJson(
            method: "POST",
            url: "\(coordUrl)/phase",
            body: ["phase": "authorize", "peer_id": iphoneNodeId]
        )
        guard authCoordCode == 200,
              (authCoordJson?["state"] as? String) == "authorized"
        else {
            return [
                "passed": false,
                "mode": "d2",
                "error": "Mac coordinator authorize failed (HTTP \(authCoordCode)): \(String(describing: authCoordJson))",
            ]
        }

        // 7. Open AEAD-encrypted live mirror WS stream (KEEP OPEN for later revocation test!)
        let liveWs = WsMirrorProbe(baseUrl: baseUrl, sessionId: sessionId)
        liveWs.connect()
        let liveWsInitial = liveWs.waitForFrames(minFrames: 2, timeoutSec: 8.0)

        // 8. Remote observe over AEAD peer channel
        let obsT0 = nowMs()
        let (obsCode, obsJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/observe",
            body: nil
        )
        let obsRttMs = nowMs() - obsT0

        // 9. Remote tap & text inside isolated Mac floating Cocoa scratch window via C-ABI FFI
        let tapOpId = UUID().uuidString.lowercased()
        let tapReq: [String: Any] = [
            "lease_id": leaseId,
            "expected_fence_epoch": fenceEpoch,
            "operation_id": tapOpId,
            "action": ["kind": "tap", "x": cx, "y": cy],
        ]
        let tapT0 = nowMs()
        let tapFfi = ffiSendAction(handle: handle, sessionId: sessionId, payload: tapReq)
        let tapRttMs = nowMs() - tapT0

        // Idempotency replay check
        let tapDupFfi = ffiSendAction(handle: handle, sessionId: sessionId, payload: tapReq)

        // Text input into isolated Mac scratch window
        let textOpId = UUID().uuidString.lowercased()
        let textT0 = nowMs()
        let textFfi = ffiSendAction(
            handle: handle,
            sessionId: sessionId,
            payload: [
                "lease_id": leaseId,
                "expected_fence_epoch": fenceEpoch,
                "operation_id": textOpId,
                "action": ["kind": "text", "text": "mgo-d2-ios"],
            ]
        )
        let textRttMs = nowMs() - textT0

        // 10. Query Mac remote audit over AEAD peer channel
        let (remAuditCode, remAuditJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/peer/peers/\(macNodeId)/audit?limit=100",
            body: nil
        )
        let remAuditEntries = (remAuditJson?["entries"] as? [[String: Any]]) ?? []
        let remAuditHasAction = remAuditEntries.contains { ($0["event_type"] as? String) == "remote_action" }
        let remAuditHasMirror = remAuditEntries.contains { ($0["event_type"] as? String) == "remote_mirror_open" }
        let remAuditRawStr = remAuditJson.flatMap { try? JSONSerialization.data(withJSONObject: $0) }
            .flatMap { String(data: $0, encoding: .utf8) } ?? ""
        let remAuditRedacted = !remAuditRawStr.contains("mgo-d2-ios")

        // 11. Prove 0ms Mac Human Preemption
        let (takeCoordCode, takeCoordJson) = httpJson(
            method: "POST",
            url: "\(coordUrl)/phase",
            body: ["phase": "mac_human_takeover"]
        )
        guard takeCoordCode == 200 else {
            liveWs.disconnect()
            return [
                "passed": false,
                "mode": "d2",
                "error": "Mac coordinator mac_human_takeover failed (HTTP \(takeCoordCode))",
            ]
        }

        let preemptT0 = nowMs()
        let preemptFfi = ffiSendAction(
            handle: handle,
            sessionId: sessionId,
            payload: [
                "lease_id": leaseId,
                "expected_fence_epoch": fenceEpoch,
                "operation_id": UUID().uuidString.lowercased(),
                "action": ["kind": "tap", "x": cx, "y": cy],
            ]
        )
        let preemptRttMs = nowMs() - preemptT0
        let preemptStatus = (preemptFfi?["status"] as? Int) ?? 0
        let preemptCode = (preemptFfi?["code"] as? String) ?? ""

        // 12. Prove 0ms Peer Revocation (kills ALREADY-OPEN mirror WS + rejects subsequent actions & audit!)
        let streamAliveBeforeRevoke = !liveWs.isClosed
        let revokeT0 = nowMs()
        let (revCoordCode, revCoordJson) = httpJson(
            method: "POST",
            url: "\(coordUrl)/phase",
            body: ["phase": "mac_release_and_revoke", "peer_id": iphoneNodeId]
        )
        let streamClosedAfterRevoke = liveWs.waitForTermination(timeoutSec: 3.0)
        let streamTermMs = nowMs() - revokeT0
        liveWs.disconnect()

        let revActT0 = nowMs()
        let revActFfi = ffiSendAction(
            handle: handle,
            sessionId: sessionId,
            payload: [
                "lease_id": leaseId,
                "expected_fence_epoch": fenceEpoch,
                "operation_id": UUID().uuidString.lowercased(),
                "action": ["kind": "tap", "x": cx, "y": cy],
            ]
        )
        let revActRttMs = nowMs() - revActT0
        let revActStatus = (revActFfi?["status"] as? Int) ?? 0
        let revActCode = (revActFfi?["code"] as? String) ?? ""

        let (revAuditCode, revAuditJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/peer/peers/\(macNodeId)/audit?limit=10",
            body: nil
        )
        let revAuditErrCode = (revAuditJson?["code"] as? String) ?? ""

        // 13. Check iPhone local JSONL audit
        let (locAuditCode, locAuditJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/audit?limit=200",
            body: nil
        )
        let locAuditTotal = (locAuditJson?["total_entries"] as? Int) ?? 0
        let locAuditComplete = (locAuditJson?["coverage_complete"] as? Bool) == true
        let locAuditEntries = (locAuditJson?["entries"] as? [[String: Any]]) ?? []
        let locAuditAllNonMock = !locAuditEntries.isEmpty && locAuditEntries.allSatisfy { ($0["is_mock"] as? Bool) == false }
        let locJsonlText = (try? String(contentsOfFile: auditPath, encoding: .utf8)) ?? ""
        let locJsonlRedacted = !locJsonlText.contains("mgo-d2-ios") && !locJsonlText.contains("iVBORw0KGgo")

        let tapResp = tapFfi?["response"] as? [String: Any]
        let tapOutcome = tapResp?["outcome"] as? [String: Any]
        let tapStatus = (tapOutcome?["status"] as? String) ?? ""
        let tapEffect = (tapOutcome?["verified_effect"] as? String) ?? ""
        let tapDupDedup = ((tapDupFfi?["response"] as? [String: Any])?["deduplicated"] as? Bool) ?? false

        let textResp = textFfi?["response"] as? [String: Any]
        let textOutcome = textResp?["outcome"] as? [String: Any]
        let textStatus = (textOutcome?["status"] as? String) ?? ""
        let textEffect = (textOutcome?["verified_effect"] as? String) ?? ""

        let unauthAllBlocked = (unauthObsCode == 403 && unauthObsErrCode == "PEER_NOT_AUTHORIZED")
            && ((unauthWsRes["closed_without_frames"] as? Bool) == true)
            && (unauthActStatus == 403 && unauthActCode == "PEER_NOT_AUTHORIZED")
            && (unauthAuditCode == 403 && unauthAuditErrCode == "PEER_NOT_AUTHORIZED")

        let passed = (remotePeerStateAfterPair == "paired_unauth")
            && unauthAllBlocked
            && ((liveWsInitial["frames_received"] as? Int) ?? 0) >= 2
            && (obsCode == 200 && (obsJson?["is_mock"] as? Bool) == false)
            && (tapStatus == "sent" && tapEffect == "confirmed" && tapDupDedup)
            && (textStatus == "sent" && textEffect == "confirmed")
            && (remAuditCode == 200 && remAuditHasAction && remAuditHasMirror && remAuditRedacted)
            && (preemptStatus == 409 && preemptCode == "HUMAN_CONTROL_ACTIVE")
            && (revCoordCode == 200 && streamAliveBeforeRevoke && streamClosedAfterRevoke)
            && (revActStatus == 403 && revActCode == "PEER_REVOKED")
            && (revAuditCode == 403 && revAuditErrCode == "PEER_REVOKED")
            && (locAuditCode == 200 && locAuditComplete && locAuditAllNonMock && locJsonlRedacted)

        return [
            "passed": passed,
            "mode": "d2",
            "is_mock": false,
            "device_name": deviceName,
            "ios_version": systemVersion,
            "iphone_node_id": iphoneNodeId,
            "mac_peer_url": macPeerUrl,
            "lan_discovery": [
                "beacon_discovered": lanBeaconDiscovered,
                "wait_ms": lanWaitMs,
                "discovered_peers_count": discoveredPeers.count,
            ],
            "pairing": [
                "rtt_ms": pairRttMs,
                "remote_state_after_pair": remotePeerStateAfterPair,
                "local_registered": pairJson["local_registered"] ?? false,
                "discover_rtt_ms": discRttMs,
                "remote_device_id": expectedRemoteId,
                "remote_device_width": macDev["width"] ?? 0,
                "remote_device_height": macDev["height"] ?? 0,
            ],
            "paired_unauth_fail_closed": [
                "all_blocked": unauthAllBlocked,
                "observe_http": unauthObsCode,
                "observe_code": unauthObsErrCode,
                "stream": unauthWsRes,
                "action_http": unauthActStatus,
                "action_code": unauthActCode,
                "audit_http": unauthAuditCode,
                "audit_code": unauthAuditErrCode,
            ],
            "authorized_mirror": liveWsInitial,
            "authorized_observe": [
                "http": obsCode,
                "rtt_ms": obsRttMs,
                "width": obsJson?["width"] ?? 0,
                "height": obsJson?["height"] ?? 0,
                "captured_at_ms": obsJson?["captured_at_ms"] ?? 0,
                "png_base64_len": (obsJson?["png_base64"] as? String)?.count ?? 0,
                "is_mock": obsJson?["is_mock"] ?? true,
            ],
            "remote_actions": [
                "tap_rtt_ms": tapRttMs,
                "tap_status": tapStatus,
                "tap_verified_effect": tapEffect,
                "tap_evidence": tapOutcome?["evidence"] ?? NSNull(),
                "tap_error": tapFfi?["error"] ?? NSNull(),
                "tap_replay_deduplicated": tapDupDedup,
                "text_rtt_ms": textRttMs,
                "text_status": textStatus,
                "text_verified_effect": textEffect,
                "text_evidence": textOutcome?["evidence"] ?? NSNull(),
                "text_error": textFfi?["error"] ?? NSNull(),
            ],
            "remote_audit": [
                "http": remAuditCode,
                "entries_count": remAuditEntries.count,
                "has_remote_action": remAuditHasAction,
                "has_remote_mirror_open": remAuditHasMirror,
                "redacted_free_text": remAuditRedacted,
            ],
            "mac_human_preemption": [
                "mac_takeover_ack": takeCoordJson ?? [:],
                "blocked_http": preemptStatus,
                "blocked_code": preemptCode,
                "blocked_rtt_ms": preemptRttMs,
            ],
            "peer_revocation": [
                "mac_revoke_ack": revCoordJson ?? [:],
                "active_stream_terminated": streamClosedAfterRevoke,
                "stream_termination_ms": streamTermMs,
                "subsequent_action_http": revActStatus,
                "subsequent_action_code": revActCode,
                "subsequent_action_rtt_ms": revActRttMs,
                "subsequent_audit_http": revAuditCode,
                "subsequent_audit_code": revAuditErrCode,
            ],
            "local_audit": [
                "total_entries": locAuditTotal,
                "coverage_complete": locAuditComplete,
                "all_is_mock_false": locAuditAllNonMock,
                "jsonl_redacted": locJsonlRedacted,
            ],
        ]
    }

    // MARK: - Direction D / D13 Real Mac Calculator & PR #66 AEAD-403 Proof

    private func runD2Calc() -> [String: Any] {
        let env = ProcessInfo.processInfo.environment
        guard let macPeerUrl = env["MGO_D2_MAC_PEER_URL"], !macPeerUrl.isEmpty,
              let coordUrl = env["MGO_D2_COORD_URL"], !coordUrl.isEmpty,
              let macNodeId = env["MGO_D2_MAC_NODE_ID"], !macNodeId.isEmpty,
              let pairingId = env["MGO_D2_PAIRING_ID"], !pairingId.isEmpty,
              let pairingCode = env["MGO_D2_PAIRING_CODE"], !pairingCode.isEmpty,
              let macX25519Pub = env["MGO_D2_MAC_X25519_PUB"], !macX25519Pub.isEmpty
        else {
            return ["passed": false, "mode": "d2_calc", "error": "Missing required MGO_D2_* environment variables"]
        }
        let macNodeName = env["MGO_D2_MAC_NODE_NAME"] ?? "Mac-D13-Calc"
        let iphoneNodeId = env["MGO_D2_IPHONE_NODE_ID"] ?? "iphone-d13-calc"
        let deviceName = DispatchQueue.main.sync { UIDevice.current.name }
        let auditPath = (NSTemporaryDirectory() as NSString)
            .appendingPathComponent("mgo-d2-calc-audit-\(UUID().uuidString).jsonl")
        defer { try? FileManager.default.removeItem(atPath: auditPath) }

        let cfg: [String: Any] = [
            "bind_addr": "127.0.0.1:0",
            "mock": false,
            "node_id": iphoneNodeId,
            "node_name": deviceName,
            "platform": "ios",
            "enable_lan_discovery": false,
            "audit_path": auditPath,
        ]
        guard let handle = startFfi(cfg: cfg) else {
            return ["passed": false, "mode": "d2_calc", "error": "mgo_mobile_start returned NULL"]
        }
        defer { mgo_mobile_stop(handle) }
        guard let baseUrl = takeCString(mgo_mobile_base_url(handle)), !baseUrl.isEmpty else {
            return ["passed": false, "mode": "d2_calc", "error": "mgo_mobile_base_url returned NULL/empty"]
        }

        let pairPayloadObj: [String: Any] = [
            "pairing_id": pairingId,
            "code": pairingCode,
            "ephemeral_x25519_pubkey_hex": macX25519Pub,
            "peer_id": macNodeId,
            "peer_name": macNodeName,
            "platform": "macos",
            "authorize_local": true,
        ]
        guard let pairPayloadData = try? JSONSerialization.data(withJSONObject: pairPayloadObj),
              let pairPayloadStr = String(data: pairPayloadData, encoding: .utf8)
        else {
            return ["passed": false, "mode": "d2_calc", "error": "failed to encode pair payload"]
        }

        let pairRaw = macPeerUrl.withCString { uPtr in
            pairPayloadStr.withCString { cPtr in
                takeCString(mgo_mobile_pair_confirm_json(handle, uPtr, cPtr))
            }
        }
        guard let pairJson = pairRaw.flatMap({ parseJsonDict($0) }),
              (pairJson["ok"] as? Bool) == true
        else {
            return ["passed": false, "mode": "d2_calc", "error": "pair_confirm failed", "pair_response": pairRaw ?? "nil"]
        }

        let (authCode, authJson) = httpJson(
            method: "POST",
            url: "\(coordUrl)/phase",
            body: ["phase": "authorize", "peer_id": iphoneNodeId]
        )
        guard authCode == 200, (authJson?["state"] as? String) == "authorized" else {
            return ["passed": false, "mode": "d2_calc", "error": "authorize failed (HTTP \(authCode))"]
        }

        // Discover remote Mac device
        _ = takeCString(mgo_mobile_discover_peers_json(handle))
        let remoteId = "remote:\(macNodeId):desktop:macos-local"
        let (openCode, openJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions",
            body: ["device_id": remoteId]
        )
        guard (200..<300).contains(openCode),
              let sessionId = openJson?["session_id"] as? String
        else {
            return ["passed": false, "mode": "d2_calc", "error": "open session failed (HTTP \(openCode)): \(String(describing: openJson))"]
        }
        defer { _ = httpJson(method: "DELETE", url: "\(baseUrl)/api/v2/sessions/\(sessionId)", body: nil) }

        let (acqCode, acqJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/ai/acquire",
            body: ["actor": "iphone-d13-calc-verifier"]
        )
        guard acqCode == 200,
              let ownerObj = acqJson?["owner"] as? [String: Any],
              let leaseId = ownerObj["lease_id"] as? String,
              let fenceEpoch = acqJson?["fence_epoch"] as? Int
        else {
            return ["passed": false, "mode": "d2_calc", "error": "ai/acquire failed (HTTP \(acqCode))"]
        }

        // 1. PR #66 live proof: unapproved high-risk LaunchApp("com.apple.settings") -> AEAD-encrypted 403 APPROVAL_REQUIRED with target approval_id
        let gateT0 = nowMs()
        let (gateCode, gateJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/ai/action",
            body: [
                "lease_id": leaseId,
                "expected_fence_epoch": fenceEpoch,
                "operation_id": UUID().uuidString.lowercased(),
                "action": ["kind": "launch_app", "app_id": "com.apple.settings"],
            ]
        )
        let gateRttMs = nowMs() - gateT0
        let gateErrCode = (gateJson?["code"] as? String) ?? ""
        let gateApprovalId = (gateJson?["approval_id"] as? String) ?? ""
        let gateApprovalObj = gateJson?["approval"] as? [String: Any]
        let gateTargetNodeId = (gateApprovalObj?["target_node_id"] as? String) ?? ""
        let gateOk = (gateCode == 403 && gateErrCode == "APPROVAL_REQUIRED" && !gateApprovalId.isEmpty && gateTargetNodeId == macNodeId)

        // 2. LaunchApp("com.apple.calculator") -> verify EffectVerdict::Confirmed
        let calcT0 = nowMs()
        let (calcCode, calcJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/ai/action",
            body: [
                "lease_id": leaseId,
                "expected_fence_epoch": fenceEpoch,
                "operation_id": UUID().uuidString.lowercased(),
                "action": ["kind": "launch_app", "app_id": "com.apple.calculator"],
            ]
        )
        let calcRttMs = nowMs() - calcT0
        let calcOutcome = calcJson?["outcome"] as? [String: Any]
        let calcStatus = (calcOutcome?["status"] as? String) ?? ""
        let calcEffect = (calcOutcome?["verified_effect"] as? String) ?? ""

        // Allow Calculator window to settle & become key before typing expression
        Thread.sleep(forTimeInterval: 0.9)

        // 3. Text("1024+2048=") -> verify EffectVerdict::Confirmed (computes 3072)
        let exprT0 = nowMs()
        let (exprCode, exprJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/ai/action",
            body: [
                "lease_id": leaseId,
                "expected_fence_epoch": fenceEpoch,
                "operation_id": UUID().uuidString.lowercased(),
                "action": ["kind": "text", "text": "1024+2048="],
            ]
        )
        let exprRttMs = nowMs() - exprT0
        let exprOutcome = exprJson?["outcome"] as? [String: Any]
        let exprStatus = (exprOutcome?["status"] as? String) ?? ""
        let exprEffect = (exprOutcome?["verified_effect"] as? String) ?? ""

        Thread.sleep(forTimeInterval: 0.5)

        // 4. Signal coordinator to capture window-scoped Calculator screenshot before quitting
        let (shotCode, shotJson) = httpJson(
            method: "POST",
            url: "\(coordUrl)/phase",
            body: ["phase": "capture_calculator", "peer_id": iphoneNodeId]
        )

        let passed = gateOk
            && (calcCode == 200 && calcStatus == "sent" && calcEffect == "confirmed")
            && (exprCode == 200 && exprStatus == "sent" && exprEffect == "confirmed")
            && (shotCode == 200 && (shotJson?["captured"] as? Bool) == true)

        return [
            "passed": passed,
            "mode": "d2_calc",
            "is_mock": false,
            "remote_device_id": remoteId,
            "pr66_approval_gate": [
                "http": gateCode,
                "code": gateErrCode,
                "approval_id": gateApprovalId,
                "target_node_id": gateTargetNodeId,
                "target_device_id": gateApprovalObj?["target_device_id"] ?? "",
                "rtt_ms": gateRttMs,
                "passed": gateOk,
            ],
            "launch_calculator": [
                "http": calcCode,
                "status": calcStatus,
                "verified_effect": calcEffect,
                "evidence": calcOutcome?["evidence"] ?? NSNull(),
                "rtt_ms": calcRttMs,
            ],
            "text_1024_plus_2048": [
                "http": exprCode,
                "status": exprStatus,
                "verified_effect": exprEffect,
                "evidence": exprOutcome?["evidence"] ?? NSNull(),
                "rtt_ms": exprRttMs,
            ],
            "screenshot": shotJson ?? [:],
        ]
    }

    // MARK: - Direction D22 (iPhone 12 Pro -> OPPO Android 12 Real Cross-Phone Control)

    private func runD22() -> [String: Any] {
        let env = ProcessInfo.processInfo.environment
        guard let oppoPeerUrl = env["MGO_D22_OPPO_PEER_URL"], !oppoPeerUrl.isEmpty,
              let coordUrl = env["MGO_D22_COORD_URL"], !coordUrl.isEmpty,
              let oppoNodeId = env["MGO_D22_OPPO_NODE_ID"], !oppoNodeId.isEmpty,
              let pairingId = env["MGO_D22_PAIRING_ID"], !pairingId.isEmpty,
              let pairingCode = env["MGO_D22_PAIRING_CODE"], !pairingCode.isEmpty,
              let oppoX25519Pub = env["MGO_D22_OPPO_X25519_PUB"], !oppoX25519Pub.isEmpty
        else {
            return ["passed": false, "mode": "d22", "error": "Missing required MGO_D22_* environment variables"]
        }
        let oppoNodeName = env["MGO_D22_OPPO_NODE_NAME"] ?? "Oppo-PDYM20-D22"
        let iphoneNodeId = env["MGO_D22_IPHONE_NODE_ID"] ?? "iphone-d22-ctrl"
        let coordToken = env["MGO_D22_COORD_TOKEN"]
        let deviceName = DispatchQueue.main.sync { UIDevice.current.name }
        let systemVersion = DispatchQueue.main.sync { UIDevice.current.systemVersion }
        let auditPath = (NSTemporaryDirectory() as NSString)
            .appendingPathComponent("mgo-d22-audit-\(UUID().uuidString).jsonl")
        defer { try? FileManager.default.removeItem(atPath: auditPath) }

        let cfg: [String: Any] = [
            "bind_addr": "127.0.0.1:0",
            "mock": false,
            "node_id": iphoneNodeId,
            "node_name": deviceName,
            "platform": "ios",
            "enable_lan_discovery": false,
            "audit_path": auditPath,
        ]
        guard let handle = startFfi(cfg: cfg) else {
            return ["passed": false, "mode": "d22", "error": "mgo_mobile_start returned NULL"]
        }
        defer { mgo_mobile_stop(handle) }
        guard let baseUrl = takeCString(mgo_mobile_base_url(handle)), !baseUrl.isEmpty else {
            return ["passed": false, "mode": "d22", "error": "mgo_mobile_base_url returned NULL/empty"]
        }

        // Optional direct Wi-Fi probe (honest transport check)
        var directWifiProbe: [String: Any] = [:]
        if let directUrl = env["MGO_D22_DIRECT_WIFI_PROBE_URL"], !directUrl.isEmpty {
            directWifiProbe = diagnoseLanConnectivity(urlString: directUrl)
        }

        // 1. 6-digit X25519 mutual-consent pairing via C-ABI mgo_mobile_pair_confirm_json
        let pairPayloadObj: [String: Any] = [
            "pairing_id": pairingId,
            "code": pairingCode,
            "ephemeral_x25519_pubkey_hex": oppoX25519Pub,
            "peer_id": oppoNodeId,
            "peer_name": oppoNodeName,
            "platform": "android",
            "authorize_local": true,
        ]
        guard let pairPayloadData = try? JSONSerialization.data(withJSONObject: pairPayloadObj),
              let pairPayloadStr = String(data: pairPayloadData, encoding: .utf8)
        else {
            return ["passed": false, "mode": "d22", "error": "failed to encode pair payload"]
        }

        let pairT0 = nowMs()
        let pairRaw = oppoPeerUrl.withCString { uPtr in
            pairPayloadStr.withCString { cPtr in
                takeCString(mgo_mobile_pair_confirm_json(handle, uPtr, cPtr))
            }
        }
        let pairRttMs = nowMs() - pairT0
        let parsedPair = pairRaw.flatMap { parseJsonDict($0) }
        guard let pairJson = parsedPair, (pairJson["ok"] as? Bool) == true else {
            return [
                "passed": false,
                "mode": "d22",
                "pair_rtt_ms": pairRttMs,
                "pair_response": parsedPair ?? ["raw": pairRaw ?? "nil"],
                "direct_wifi_probe": directWifiProbe,
                "error": "mgo_mobile_pair_confirm_json failed against OPPO peer endpoint",
            ]
        }
        let remotePeerStateAfterPair = (pairJson["remote_peer"] as? [String: Any])?["state"] as? String ?? ""

        // 2. Discover remote:<oppo_node_id>:mobile-self:android
        let discT0 = nowMs()
        let discRaw = takeCString(mgo_mobile_discover_peers_json(handle))
        let discRttMs = nowMs() - discT0
        let discJson = discRaw.flatMap { parseJsonDict($0) }
        let devices = (discJson?["devices"] as? [[String: Any]]) ?? []
        let expectedRemoteId = "remote:\(oppoNodeId):mobile-self:android"
        guard let oppoDev = devices.first(where: { ($0["id"] as? String) == expectedRemoteId }) else {
            return [
                "passed": false,
                "mode": "d22",
                "pair_response": pairJson,
                "devices_seen": devices,
                "error": "remote Android device \(expectedRemoteId) not discovered after pairing",
            ]
        }

        // 3. Open session + acquire AI lease
        let (openCode, openJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions",
            body: ["device_id": expectedRemoteId]
        )
        guard (200..<300).contains(openCode),
              let sessionId = openJson?["session_id"] as? String
        else {
            return ["passed": false, "mode": "d22", "error": "open session failed (HTTP \(openCode)): \(String(describing: openJson))"]
        }
        defer { _ = httpJson(method: "DELETE", url: "\(baseUrl)/api/v2/sessions/\(sessionId)", body: nil) }

        let (acqCode, acqJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/ai/acquire",
            body: ["actor": "iphone-d22-ai"]
        )
        guard acqCode == 200,
              let ownerObj = acqJson?["owner"] as? [String: Any],
              let leaseId = ownerObj["lease_id"] as? String,
              let fenceEpoch = acqJson?["fence_epoch"] as? Int
        else {
            return ["passed": false, "mode": "d22", "error": "ai/acquire failed (HTTP \(acqCode))"]
        }

        // 4. 4-Channel PairedUnauth Fail-Closed Check (observe / mirror / action / audit)
        let (unauthObsCode, unauthObsJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/observe",
            body: nil
        )
        let unauthObsErrCode = (unauthObsJson?["code"] as? String) ?? ""

        let unauthWs = WsMirrorProbe(baseUrl: baseUrl, sessionId: sessionId)
        unauthWs.connect()
        let unauthWsRes = unauthWs.waitForCloseOrFrame(timeoutSec: 3.5)
        unauthWs.disconnect()

        let unauthActFfi = ffiSendAction(
            handle: handle,
            sessionId: sessionId,
            payload: [
                "lease_id": leaseId,
                "expected_fence_epoch": fenceEpoch,
                "operation_id": UUID().uuidString.lowercased(),
                "action": ["kind": "key", "key": "Home"],
            ]
        )
        let unauthActStatus = (unauthActFfi?["status"] as? Int) ?? 0
        let unauthActCode = (unauthActFfi?["code"] as? String) ?? ""

        let (unauthAuditCode, unauthAuditJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/peer/peers/\(oppoNodeId)/audit?limit=20",
            body: nil
        )
        let unauthAuditErrCode = (unauthAuditJson?["code"] as? String) ?? ""

        // 5. Explicit OPPO authorization (observe + control)
        let (authCoordCode, authCoordJson) = httpJson(
            method: "POST",
            url: "\(coordUrl)/phase",
            body: ["phase": "authorize", "peer_id": iphoneNodeId],
            coordToken: coordToken
        )
        guard authCoordCode == 200, (authCoordJson?["state"] as? String) == "authorized" else {
            return ["passed": false, "mode": "d22", "error": "OPPO authorize failed (HTTP \(authCoordCode)): \(String(describing: authCoordJson))"]
        }

        // 6. ChaCha20-Poly1305 AEAD encrypted live 1080x2400 OPPO mirror WS (KEEP OPEN for revocation!)
        let liveWs = WsMirrorProbe(baseUrl: baseUrl, sessionId: sessionId)
        liveWs.connect()
        let liveWsInitial = liveWs.waitForFrames(minFrames: 2, timeoutSec: 12.0)

        // 7. ChaCha20-Poly1305 AEAD Remote Observe
        let obsT0 = nowMs()
        let (obsCode, obsJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/observe",
            body: nil
        )
        let obsRttMs = nowMs() - obsT0

        // 8. PR #66 TARGET-AUTHORITATIVE CROSS-PEER HIGH-RISK APPROVAL LIVE PROOF:
        //    Unapproved LaunchApp("com.android.settings") -> AEAD 403 APPROVAL_REQUIRED with OPPO target approval_id
        let gateT0 = nowMs()
        let (gateCode, gateJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/ai/action",
            body: [
                "lease_id": leaseId,
                "expected_fence_epoch": fenceEpoch,
                "operation_id": UUID().uuidString.lowercased(),
                "action": ["kind": "launch_app", "app_id": "com.android.settings"],
            ]
        )
        let gateRttMs = nowMs() - gateT0
        let gateErrCode = (gateJson?["code"] as? String) ?? ""
        let gateApprovalId = (gateJson?["approval_id"] as? String) ?? ""
        let gateApprovalObj = gateJson?["approval"] as? [String: Any]
        let gateTargetNodeId = (gateApprovalObj?["target_node_id"] as? String) ?? ""
        let gateTargetDeviceId = (gateApprovalObj?["target_device_id"] as? String) ?? ""
        let gateOk = (gateCode == 403 && gateErrCode == "APPROVAL_REQUIRED"
            && !gateApprovalId.isEmpty && gateTargetNodeId == oppoNodeId
            && gateTargetDeviceId == "mobile-self:android")

        // Local loopback human approval on OPPO issues OPPO-signed single-use HMAC ApprovalToken
        let (apprCoordCode, apprCoordJson) = httpJson(
            method: "POST",
            url: "\(coordUrl)/phase",
            body: ["phase": "approve_pending", "approval_id": gateApprovalId],
            coordToken: coordToken
        )
        guard apprCoordCode == 200,
              let approvalToken = apprCoordJson?["token"] as? [String: Any]
        else {
            liveWs.disconnect()
            return [
                "passed": false,
                "mode": "d22",
                "pr66_gate": ["http": gateCode, "code": gateErrCode, "approval_id": gateApprovalId],
                "error": "OPPO approve_pending failed (HTTP \(apprCoordCode)): \(String(describing: apprCoordJson))",
            ]
        }
        let tokenSig = (approvalToken["signature"] as? String) ?? ""

        // Forward OPPO-signed ApprovalToken over AEAD -> OPPO verifies & executes LaunchApp("com.android.settings")
        let launchOpId = UUID().uuidString.lowercased()
        let launchT0 = nowMs()
        let (launchCode, launchJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/ai/action",
            body: [
                "lease_id": leaseId,
                "expected_fence_epoch": fenceEpoch,
                "operation_id": launchOpId,
                "approval_token": approvalToken,
                "action": ["kind": "launch_app", "app_id": "com.android.settings"],
            ]
        )
        let launchRttMs = nowMs() - launchT0
        let launchOutcome = launchJson?["outcome"] as? [String: Any]
        let launchStatus = (launchOutcome?["status"] as? String) ?? ""
        let launchEffect = (launchOutcome?["verified_effect"] as? String) ?? ""

        // Idempotency replay check with identical operation_id
        let (launchDupCode, launchDupJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/ai/action",
            body: [
                "lease_id": leaseId,
                "expected_fence_epoch": fenceEpoch,
                "operation_id": launchOpId,
                "action": ["kind": "launch_app", "app_id": "com.android.settings"],
            ]
        )
        let launchDupDedup = (launchDupJson?["deduplicated"] as? Bool) ?? false

        // Wait briefly for Android Settings UI, then ask coordinator to capture live mgo.app dual-phone screenshot
        Thread.sleep(forTimeInterval: 0.7)
        let (_, shotJson) = httpJson(
            method: "POST",
            url: "\(coordUrl)/phase",
            body: ["phase": "capture_settings", "peer_id": iphoneNodeId],
            coordToken: coordToken
        )

        // 9. iPhone sends Key("Home") -> EffectVerdict::Confirmed returning OPPO to Home Screen
        let homeT0 = nowMs()
        let (homeCode, homeJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/sessions/\(sessionId)/ai/action",
            body: [
                "lease_id": leaseId,
                "expected_fence_epoch": fenceEpoch,
                "operation_id": UUID().uuidString.lowercased(),
                "action": ["kind": "key", "key": "Home"],
            ]
        )
        let homeRttMs = nowMs() - homeT0
        let homeOutcome = homeJson?["outcome"] as? [String: Any]
        let homeStatus = (homeOutcome?["status"] as? String) ?? ""
        let homeEffect = (homeOutcome?["verified_effect"] as? String) ?? ""

        // 10. Authorized AEAD Remote Audit
        let (remAuditCode, remAuditJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/peer/peers/\(oppoNodeId)/audit?limit=100",
            body: nil
        )
        let remAuditEntries = (remAuditJson?["entries"] as? [[String: Any]]) ?? []
        let remAuditHasAction = remAuditEntries.contains { ($0["event_type"] as? String) == "remote_action" }
        let remAuditHasMirror = remAuditEntries.contains { ($0["event_type"] as? String) == "remote_mirror_open" }

        // 11. OPPO local 0ms Human Preemption -> iPhone remote action rejected with 409 HUMAN_CONTROL_ACTIVE
        let (takeCoordCode, takeCoordJson) = httpJson(
            method: "POST",
            url: "\(coordUrl)/phase",
            body: ["phase": "oppo_human_takeover", "peer_id": iphoneNodeId],
            coordToken: coordToken
        )
        guard takeCoordCode == 200 else {
            liveWs.disconnect()
            return ["passed": false, "mode": "d22", "error": "OPPO human_takeover failed (HTTP \(takeCoordCode))"]
        }
        let preemptT0 = nowMs()
        let preemptFfi = ffiSendAction(
            handle: handle,
            sessionId: sessionId,
            payload: [
                "lease_id": leaseId,
                "expected_fence_epoch": fenceEpoch,
                "operation_id": UUID().uuidString.lowercased(),
                "action": ["kind": "key", "key": "Home"],
            ]
        )
        let preemptRttMs = nowMs() - preemptT0
        let preemptStatus = (preemptFfi?["status"] as? Int) ?? 0
        let preemptCode = (preemptFfi?["code"] as? String) ?? ""

        // 12. OPPO local 0ms Revocation -> active AEAD mirror WS terminated + subsequent action & audit 403 PEER_REVOKED
        let streamAliveBeforeRevoke = !liveWs.isClosed
        let revokeT0 = nowMs()
        let (revCoordCode, revCoordJson) = httpJson(
            method: "POST",
            url: "\(coordUrl)/phase",
            body: ["phase": "oppo_release_and_revoke", "peer_id": iphoneNodeId],
            coordToken: coordToken
        )
        let streamClosedAfterRevoke = liveWs.waitForTermination(timeoutSec: 3.5)
        let streamTermMs = nowMs() - revokeT0
        liveWs.disconnect()

        let revActT0 = nowMs()
        let revActFfi = ffiSendAction(
            handle: handle,
            sessionId: sessionId,
            payload: [
                "lease_id": leaseId,
                "expected_fence_epoch": fenceEpoch,
                "operation_id": UUID().uuidString.lowercased(),
                "action": ["kind": "key", "key": "Home"],
            ]
        )
        let revActRttMs = nowMs() - revActT0
        let revActStatus = (revActFfi?["status"] as? Int) ?? 0
        let revActCode = (revActFfi?["code"] as? String) ?? ""

        let (revAuditCode, revAuditJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/peer/peers/\(oppoNodeId)/audit?limit=10",
            body: nil
        )
        let revAuditErrCode = (revAuditJson?["code"] as? String) ?? ""

        // 13. Complete redacted JSONL audit check on iPhone
        let (locAuditCode, locAuditJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/audit?limit=200",
            body: nil
        )
        let locAuditTotal = (locAuditJson?["total_entries"] as? Int) ?? 0
        let locAuditComplete = (locAuditJson?["coverage_complete"] as? Bool) == true
        let locAuditEntries = (locAuditJson?["entries"] as? [[String: Any]]) ?? []
        let locAuditAllNonMock = !locAuditEntries.isEmpty && locAuditEntries.allSatisfy { ($0["is_mock"] as? Bool) == false }
        let locJsonlText = (try? String(contentsOfFile: auditPath, encoding: .utf8)) ?? ""
        let locJsonlLines = locJsonlText.split(separator: "\n").filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty }.count
        let locJsonlRedacted = !locJsonlText.contains("iVBORw0KGgo") && (tokenSig.isEmpty || !locJsonlText.contains(tokenSig))

        let unauthAllBlocked = (unauthObsCode == 403 && unauthObsErrCode == "PEER_NOT_AUTHORIZED")
            && ((unauthWsRes["closed_without_frames"] as? Bool) == true)
            && (unauthActStatus == 403 && unauthActCode == "PEER_NOT_AUTHORIZED")
            && (unauthAuditCode == 403 && unauthAuditErrCode == "PEER_NOT_AUTHORIZED")

        let mirrorNonBlack = (liveWsInitial["non_black_ratio"] as? Double) ?? 0.0
        let passed = (remotePeerStateAfterPair == "paired_unauth")
            && unauthAllBlocked
            && ((liveWsInitial["frames_received"] as? Int) ?? 0) >= 2
            && mirrorNonBlack > 0.8
            && (obsCode == 200 && (obsJson?["is_mock"] as? Bool) == false)
            && gateOk
            && (launchCode == 200 && launchStatus == "sent" && launchEffect == "confirmed" && launchDupCode == 200 && launchDupDedup)
            && (homeCode == 200 && homeStatus == "sent" && homeEffect == "confirmed")
            && (remAuditCode == 200 && remAuditHasAction && remAuditHasMirror)
            && (preemptStatus == 409 && preemptCode == "HUMAN_CONTROL_ACTIVE")
            && (revCoordCode == 200 && streamAliveBeforeRevoke && streamClosedAfterRevoke)
            && (revActStatus == 403 && revActCode == "PEER_REVOKED")
            && (revAuditCode == 403 && revAuditErrCode == "PEER_REVOKED")
            && (locAuditCode == 200 && locAuditComplete && locAuditAllNonMock && locJsonlRedacted)

        return [
            "passed": passed,
            "mode": "d22",
            "is_mock": false,
            "device_name": deviceName,
            "ios_version": systemVersion,
            "iphone_node_id": iphoneNodeId,
            "oppo_peer_url": oppoPeerUrl,
            "direct_wifi_probe": directWifiProbe,
            "pairing": [
                "rtt_ms": pairRttMs,
                "remote_state_after_pair": remotePeerStateAfterPair,
                "local_registered": pairJson["local_registered"] ?? false,
                "discover_rtt_ms": discRttMs,
                "remote_device_id": expectedRemoteId,
                "remote_device_width": oppoDev["width"] ?? 0,
                "remote_device_height": oppoDev["height"] ?? 0,
            ],
            "paired_unauth_fail_closed": [
                "all_blocked": unauthAllBlocked,
                "observe_http": unauthObsCode,
                "observe_code": unauthObsErrCode,
                "stream": unauthWsRes,
                "action_http": unauthActStatus,
                "action_code": unauthActCode,
                "audit_http": unauthAuditCode,
                "audit_code": unauthAuditErrCode,
            ],
            "authorized_mirror": liveWsInitial,
            "authorized_observe": [
                "http": obsCode,
                "rtt_ms": obsRttMs,
                "width": obsJson?["width"] ?? 0,
                "height": obsJson?["height"] ?? 0,
                "captured_at_ms": obsJson?["captured_at_ms"] ?? 0,
                "png_base64_len": (obsJson?["png_base64"] as? String)?.count ?? 0,
                "is_mock": obsJson?["is_mock"] ?? true,
            ],
            "pr66_approval_gate": [
                "unapproved_http": gateCode,
                "unapproved_code": gateErrCode,
                "approval_id": gateApprovalId,
                "target_node_id": gateTargetNodeId,
                "target_device_id": gateTargetDeviceId,
                "rtt_ms": gateRttMs,
                "passed": gateOk,
                "target_pending_matched": apprCoordJson?["pending_matched"] ?? false,
                "token_issued": !tokenSig.isEmpty,
            ],
            "approved_launch_settings": [
                "http": launchCode,
                "rtt_ms": launchRttMs,
                "status": launchStatus,
                "verified_effect": launchEffect,
                "evidence": launchOutcome?["evidence"] ?? NSNull(),
                "replay_http": launchDupCode,
                "replay_deduplicated": launchDupDedup,
                "screenshot": shotJson ?? [:],
            ],
            "key_home": [
                "http": homeCode,
                "rtt_ms": homeRttMs,
                "status": homeStatus,
                "verified_effect": homeEffect,
                "evidence": homeOutcome?["evidence"] ?? NSNull(),
            ],
            "remote_audit": [
                "http": remAuditCode,
                "entries_count": remAuditEntries.count,
                "has_remote_action": remAuditHasAction,
                "has_remote_mirror_open": remAuditHasMirror,
            ],
            "oppo_human_preemption": [
                "oppo_takeover_ack": takeCoordJson ?? [:],
                "blocked_http": preemptStatus,
                "blocked_code": preemptCode,
                "blocked_rtt_ms": preemptRttMs,
            ],
            "peer_revocation": [
                "oppo_revoke_ack": revCoordJson ?? [:],
                "stream_alive_before_revoke": streamAliveBeforeRevoke,
                "active_stream_terminated": streamClosedAfterRevoke,
                "stream_termination_ms": streamTermMs,
                "subsequent_action_http": revActStatus,
                "subsequent_action_code": revActCode,
                "subsequent_action_rtt_ms": revActRttMs,
                "subsequent_audit_http": revAuditCode,
                "subsequent_audit_code": revAuditErrCode,
            ],
            "local_audit": [
                "total_entries": locAuditTotal,
                "coverage_complete": locAuditComplete,
                "all_is_mock_false": locAuditAllNonMock,
                "jsonl_lines": locJsonlLines,
                "jsonl_redacted": locJsonlRedacted,
            ],
        ]
    }

    // MARK: - Direction D20 Target Node (Physical iPhone 12 Pro Controlled by OPPO Android 12)

    private func runD20Target() -> [String: Any] {
        var bgTask: UIBackgroundTaskIdentifier = .invalid
        DispatchQueue.main.sync {
            bgTask = UIApplication.shared.beginBackgroundTask(withName: "mgo-d20-target") {
                if bgTask != .invalid {
                    UIApplication.shared.endBackgroundTask(bgTask)
                    bgTask = .invalid
                }
            }
        }
        defer {
            DispatchQueue.main.sync {
                if bgTask != .invalid {
                    UIApplication.shared.endBackgroundTask(bgTask)
                    bgTask = .invalid
                }
            }
        }

        let env = ProcessInfo.processInfo.environment
        guard let coordUrl = env["MGO_D20_COORD_URL"], !coordUrl.isEmpty else {
            return ["passed": false, "mode": "d20_target", "error": "Missing MGO_D20_COORD_URL"]
        }
        let coordToken = env["MGO_D20_COORD_TOKEN"]
        let iosSelfUrl = env["MGO_IOS_SELF_URL"] ?? "http://127.0.0.1:8187"
        let peerBindAddr = env["MGO_D20_PEER_BIND"] ?? "[::]:17385"
        let iphoneNodeId = env["MGO_D20_IPHONE_NODE_ID"] ?? "iphone-d20-target"
        let androidNodeId = env["MGO_D20_ANDROID_NODE_ID"] ?? "oppo-d20-ctrl"
        let deviceName = DispatchQueue.main.sync { UIDevice.current.name }
        let systemVersion = DispatchQueue.main.sync { UIDevice.current.systemVersion }
        let auditPath = (NSTemporaryDirectory() as NSString)
            .appendingPathComponent("mgo-d20-target-audit-\(UUID().uuidString).jsonl")
        defer { try? FileManager.default.removeItem(atPath: auditPath) }

        let cfg: [String: Any] = [
            "bind_addr": "127.0.0.1:0",
            "peer_bind_addr": peerBindAddr,
            "mock": false,
            "node_id": iphoneNodeId,
            "node_name": deviceName,
            "platform": "ios",
            "ios_self_url": iosSelfUrl,
            "enable_lan_discovery": false,
            "audit_path": auditPath,
        ]
        guard let handle = startFfi(cfg: cfg) else {
            return ["passed": false, "mode": "d20_target", "error": "mgo_mobile_start returned NULL (peer_bind=\(peerBindAddr))"]
        }
        defer { mgo_mobile_stop(handle) }
        guard let baseUrl = takeCString(mgo_mobile_base_url(handle)), !baseUrl.isEmpty else {
            return ["passed": false, "mode": "d20_target", "error": "mgo_mobile_base_url returned NULL/empty"]
        }

        // Verify mobile-self:ios is ready & non-mock and retrieve bound peer_base_url
        guard let discRaw = takeCString(mgo_mobile_discover_peers_json(handle)),
              let discJson = parseJsonDict(discRaw),
              (discJson["ok"] as? Bool) == true
        else {
            return ["passed": false, "mode": "d20_target", "error": "mgo_mobile_discover_peers_json failed"]
        }
        let devices = (discJson["devices"] as? [[String: Any]]) ?? []
        guard let iosDev = devices.first(where: { ($0["id"] as? String) == "mobile-self:ios" }),
              (iosDev["state"] as? String) == "ready",
              (iosDev["is_mock"] as? Bool) == false
        else {
            return [
                "passed": false,
                "mode": "d20_target",
                "devices_seen": devices,
                "error": "mobile-self:ios not ready/non-mock on iPhone target",
            ]
        }
        let peerBaseUrl = (discJson["peer_base_url"] as? String) ?? ""

        // Initiate 6-digit X25519 pairing challenge locally on iPhone
        let (initCode, initJson) = httpJson(
            method: "POST",
            url: "\(baseUrl)/api/v2/peer/pair/init",
            body: [
                "peer_id": androidNodeId,
                "peer_name": "OPPO PDYM20 Android 12",
                "base_url": "http://127.0.0.1:0",
                "platform": "android",
            ]
        )
        guard (200..<300).contains(initCode),
              let pairingId = initJson?["pairing_id"] as? String,
              let pairingCode = initJson?["pairing_code"] as? String,
              let x25519Pub = initJson?["ephemeral_x25519_pubkey_hex"] as? String
        else {
            return ["passed": false, "mode": "d20_target", "error": "pair/init failed (HTTP \(initCode)): \(String(describing: initJson))"]
        }

        // Notify coordinator that iPhone target peer daemon is ready
        let (readyCode, _) = httpJson(
            method: "POST",
            url: "\(coordUrl)/d20_ready",
            body: [
                "node_id": iphoneNodeId,
                "node_name": deviceName,
                "ios_version": systemVersion,
                "peer_base_url": peerBaseUrl,
                "pairing_id": pairingId,
                "pairing_code": pairingCode,
                "ephemeral_x25519_pubkey_hex": x25519Pub,
                "device": iosDev,
            ],
            coordToken: coordToken
        )
        guard readyCode == 200 else {
            return ["passed": false, "mode": "d20_target", "error": "coordinator /d20_ready failed (HTTP \(readyCode))"]
        }

        // Event loop: handle target-side local loopback human commands until coordinator sends "finish"
        var localSessionId: String? = nil
        var issuedTokenSignature = ""
        var phaseLog: [[String: Any]] = []
        let deadline = Date().addingTimeInterval(150.0)
        var finishedCleanly = false

        while Date() < deadline {
            let (cmdCode, cmdJson) = httpJson(
                method: "GET",
                url: "\(coordUrl)/d20_cmd",
                body: nil,
                coordToken: coordToken
            )
            if cmdCode == 204 || cmdJson == nil {
                Thread.sleep(forTimeInterval: 0.1)
                continue
            }
            guard let cmd = cmdJson,
                  let reqId = cmd["req_id"] as? String,
                  let phase = cmd["phase"] as? String
            else {
                Thread.sleep(forTimeInterval: 0.1)
                continue
            }

            var respHttp = 200
            var respBody: [String: Any] = [:]

            switch phase {
            case "authorize":
                let peerId = (cmd["peer_id"] as? String) ?? androidNodeId
                let (sc, body) = httpJson(
                    method: "POST",
                    url: "\(baseUrl)/api/v2/peer/authorize",
                    body: ["peer_id": peerId, "scopes": ["observe", "control"]]
                )
                respHttp = sc
                respBody = body ?? [:]

            case "approve_pending":
                let approvalId = (cmd["approval_id"] as? String) ?? ""
                let (_, pendRaw) = httpJsonAny(
                    method: "GET",
                    url: "\(baseUrl)/api/v2/approvals/pending",
                    body: nil
                )
                let pendingArr = (pendRaw as? [[String: Any]]) ?? []
                let matched = pendingArr.contains { ($0["pending_id"] as? String) == approvalId }
                let (sc, tok) = httpJson(
                    method: "POST",
                    url: "\(baseUrl)/api/v2/approvals/\(approvalId)/approve",
                    body: ["approver": "iphone-local-owner-d20"]
                )
                if let sig = tok?["signature"] as? String {
                    issuedTokenSignature = sig
                }
                respHttp = sc
                respBody = [
                    "pending_matched": matched,
                    "pending_count_before": pendingArr.count,
                    "token": tok ?? [:],
                ]

            case "ios_human_takeover":
                let (sOpen, sBody) = httpJson(
                    method: "POST",
                    url: "\(baseUrl)/api/v2/sessions",
                    body: ["device_id": "mobile-self:ios"]
                )
                if (200..<300).contains(sOpen), let sid = sBody?["session_id"] as? String {
                    localSessionId = sid
                    let (sc, tk) = httpJson(
                        method: "POST",
                        url: "\(baseUrl)/api/v2/sessions/\(sid)/human/takeover",
                        body: ["reason": "d20_iphone_owner_preempt"]
                    )
                    respHttp = sc
                    respBody = tk ?? [:]
                } else {
                    respHttp = sOpen
                    respBody = sBody ?? ["error": "open local ios session failed"]
                }

            case "ios_release_and_revoke":
                let peerId = (cmd["peer_id"] as? String) ?? androidNodeId
                var relRes: [String: Any] = [:]
                if let sid = localSessionId {
                    let (_, r) = httpJson(
                        method: "POST",
                        url: "\(baseUrl)/api/v2/sessions/\(sid)/human/release",
                        body: nil
                    )
                    relRes = r ?? [:]
                    _ = httpJson(method: "DELETE", url: "\(baseUrl)/api/v2/sessions/\(sid)", body: nil)
                    localSessionId = nil
                }
                let (sc, rev) = httpJson(
                    method: "POST",
                    url: "\(baseUrl)/api/v2/peer/revoke",
                    body: ["peer_id": peerId]
                )
                respHttp = sc
                respBody = ["release": relRes, "revoke": rev ?? [:]]

            case "finish":
                finishedCleanly = true
                respHttp = 200
                respBody = ["ok": true]

            default:
                respHttp = 400
                respBody = ["error": "unknown phase \(phase)"]
            }

            phaseLog.append(["phase": phase, "http": respHttp, "ts_ms": nowMs()])
            _ = httpJson(
                method: "POST",
                url: "\(coordUrl)/d20_resp",
                body: ["req_id": reqId, "http": respHttp, "body": respBody],
                coordToken: coordToken
            )
            if finishedCleanly {
                break
            }
        }

        // Verify complete redacted JSONL audit on physical iPhone target
        let (auditCode, auditJson) = httpJson(
            method: "GET",
            url: "\(baseUrl)/api/v2/audit?limit=200",
            body: nil
        )
        let auditTotal = (auditJson?["total_entries"] as? Int) ?? 0
        let auditComplete = (auditJson?["coverage_complete"] as? Bool) == true
        let auditGaps = (auditJson?["gaps"] as? [Any]) ?? []
        let auditEntries = (auditJson?["entries"] as? [[String: Any]]) ?? []
        let auditAllNonMock = !auditEntries.isEmpty && auditEntries.allSatisfy { ($0["is_mock"] as? Bool) == false }
        let jsonlText = (try? String(contentsOfFile: auditPath, encoding: .utf8)) ?? ""
        let jsonlLines = jsonlText.split(separator: "\n").filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty }.count
        let jsonlRedacted = !jsonlText.contains("iVBORw0KGgo")
            && (issuedTokenSignature.isEmpty || !jsonlText.contains(issuedTokenSignature))

        let passed = finishedCleanly
            && auditCode == 200
            && auditComplete
            && auditGaps.isEmpty
            && auditAllNonMock
            && jsonlLines == auditTotal
            && jsonlRedacted

        let report: [String: Any] = [
            "passed": passed,
            "mode": "d20_target",
            "is_mock": false,
            "node_id": iphoneNodeId,
            "device_name": deviceName,
            "ios_version": systemVersion,
            "peer_base_url": peerBaseUrl,
            "phases": phaseLog,
            "audit": [
                "total_entries": auditTotal,
                "coverage_complete": auditComplete,
                "gaps_count": auditGaps.count,
                "all_is_mock_false": auditAllNonMock,
                "jsonl_lines": jsonlLines,
                "jsonl_redacted": jsonlRedacted,
            ],
        ]
        _ = httpJson(method: "POST", url: "\(coordUrl)/d20_done", body: report, coordToken: coordToken)
        return report
    }

    // MARK: - Helpers

    private func startFfi(cfg: [String: Any]) -> OpaquePointer? {
        guard let data = try? JSONSerialization.data(withJSONObject: cfg),
              let str = String(data: data, encoding: .utf8)
        else { return nil }
        return str.withCString { mgo_mobile_start($0) }
    }

    private func ffiSendAction(handle: OpaquePointer, sessionId: String, payload: [String: Any]) -> [String: Any]? {
        guard let data = try? JSONSerialization.data(withJSONObject: payload),
              let str = String(data: data, encoding: .utf8)
        else { return nil }
        let raw = sessionId.withCString { sPtr in
            str.withCString { aPtr in
                takeCString(mgo_mobile_send_action_json(handle, sPtr, aPtr))
            }
        }
        return raw.flatMap { parseJsonDict($0) }
    }

    private func takeCString(_ ptr: UnsafeMutablePointer<CChar>?) -> String? {
        guard let ptr else { return nil }
        defer { mgo_mobile_string_free(ptr) }
        return String(cString: ptr)
    }

    private func parseJsonDict(_ raw: String) -> [String: Any]? {
        guard let data = raw.data(using: .utf8),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any]
        else { return nil }
        return obj
    }

    private func httpJson(
        method: String,
        url: String,
        body: [String: Any]?,
        coordToken: String? = nil
    ) -> (Int, [String: Any]?) {
        let (code, anyObj) = httpJsonAny(method: method, url: url, body: body, coordToken: coordToken)
        return (code, anyObj as? [String: Any])
    }

    private func httpJsonAny(
        method: String,
        url: String,
        body: [String: Any]?,
        coordToken: String? = nil
    ) -> (Int, Any?) {
        guard let u = URL(string: url) else { return (0, nil) }
        var req = URLRequest(url: u, timeoutInterval: 25)
        req.httpMethod = method
        if let coordToken, !coordToken.isEmpty {
            req.setValue(coordToken, forHTTPHeaderField: "X-Mgo-Coord-Token")
        }
        if let body {
            req.setValue("application/json", forHTTPHeaderField: "Content-Type")
            req.httpBody = try? JSONSerialization.data(withJSONObject: body)
        }
        let sema = DispatchSemaphore(value: 0)
        var status = 0
        var parsed: Any? = nil
        directSession.dataTask(with: req) { data, resp, err in
            if let http = resp as? HTTPURLResponse {
                status = http.statusCode
            }
            if let data, !data.isEmpty, let obj = try? JSONSerialization.jsonObject(with: data) {
                parsed = obj
            } else if let err {
                parsed = ["transport_error": err.localizedDescription]
            }
            sema.signal()
        }.resume()
        _ = sema.wait(timeout: .now() + 30)
        return (status, parsed)
    }

    private func diagnoseLanConnectivity(urlString: String) -> [String: Any] {
        var ifaces: [[String: String]] = []
        var ifaddr: UnsafeMutablePointer<ifaddrs>?
        if getifaddrs(&ifaddr) == 0, let first = ifaddr {
            defer { freeifaddrs(first) }
            var ptr: UnsafeMutablePointer<ifaddrs>? = first
            while let cur = ptr {
                let flags = Int32(cur.pointee.ifa_flags)
                let isUp = (flags & IFF_UP) != 0
                if isUp, let sa = cur.pointee.ifa_addr {
                    let family = sa.pointee.sa_family
                    if family == UInt8(AF_INET) || family == UInt8(AF_INET6) {
                        var hostBuf = [CChar](repeating: 0, count: Int(NI_MAXHOST))
                        let saLen = socklen_t(sa.pointee.sa_len)
                        if getnameinfo(sa, saLen, &hostBuf, socklen_t(hostBuf.count), nil, 0, NI_NUMERICHOST) == 0 {
                            let name = String(cString: cur.pointee.ifa_name)
                            let addr = String(cString: hostBuf)
                            if name.hasPrefix("en") || name.hasPrefix("pdp") || name.hasPrefix("utun") || name.hasPrefix("anpi") {
                                ifaces.append(["if": name, "family": family == UInt8(AF_INET) ? "ipv4" : "ipv6", "addr": addr])
                            }
                        }
                    }
                }
                ptr = cur.pointee.ifa_next
            }
        }

        var posixErr: [String: Any] = [:]
        if let u = URL(string: urlString), let host = u.host, let port = u.port {
            let fd = Darwin.socket(AF_INET, SOCK_STREAM, 0)
            if fd >= 0 {
                defer { Darwin.close(fd) }
                var addr = sockaddr_in()
                addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
                addr.sin_family = sa_family_t(AF_INET)
                addr.sin_port = UInt16(port).bigEndian
                inet_pton(AF_INET, host, &addr.sin_addr)
                let rc = withUnsafePointer(to: &addr) {
                    $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                        Darwin.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
                    }
                }
                if rc == 0 {
                    posixErr = ["connect_rc": 0]
                } else {
                    let err = errno
                    posixErr = [
                        "connect_rc": rc,
                        "errno": err,
                        "strerror": String(cString: strerror(err)),
                    ]
                }
            }
        }
        return ["interfaces": ifaces, "posix_tcp_probe": posixErr]
    }

    private func nowMs() -> UInt64 {
        UInt64(Date().timeIntervalSince1970 * 1000.0)
    }

    private func emitResultAndExit(_ result: [String: Any]) {
        let data = (try? JSONSerialization.data(withJSONObject: result, options: [.prettyPrinted, .sortedKeys]))
            ?? Data("{\"passed\":false,\"error\":\"json_encode_failed\"}".utf8)
        let jsonStr = String(data: data, encoding: .utf8) ?? "{}"
        let out = "\nMGO_VERIFY_JSON_BEGIN\n\(jsonStr)\nMGO_VERIFY_JSON_END\n"
        fputs(out, stdout)
        fflush(stdout)
        let ok = (result["passed"] as? Bool) == true
        // Give devicectl console stream a brief flush window before terminating.
        Thread.sleep(forTimeInterval: 0.3)
        exit(ok ? 0 : 1)
    }
}

// MARK: - Synchronous WebSocket Mirror Probe (for real-hardware frame + revocation checks)

private final class WsMirrorProbe {
    private let wsUrl: URL
    private var task: URLSessionWebSocketTask?
    private let lock = NSLock()
    private var initMsg: [String: Any]? = nil
    private var frameCount = 0
    private var validPngCount = 0
    private var lastFrameBytes = 0
    private var lastNonBlackRatio: Double = 0.0
    private var firstFrameRttMs: UInt64 = 0
    private var connectMs: UInt64 = 0
    private var closed = false
    private var closeError: String? = nil

    init(baseUrl: String, sessionId: String) {
        let wsBase = baseUrl
            .replacingOccurrences(of: "https://", with: "wss://")
            .replacingOccurrences(of: "http://", with: "ws://")
        self.wsUrl = URL(string: "\(wsBase)/ws/v2/sessions/\(sessionId)/mirror")!
    }

    func connect() {
        let ws = URLSession.shared.webSocketTask(with: wsUrl)
        ws.maximumMessageSize = 16 * 1024 * 1024
        lock.lock()
        task = ws
        connectMs = UInt64(Date().timeIntervalSince1970 * 1000.0)
        closed = false
        lock.unlock()
        ws.resume()
        receiveLoop(ws: ws)
    }

    func disconnect() {
        lock.lock()
        let ws = task
        task = nil
        closed = true
        lock.unlock()
        ws?.cancel(with: .goingAway, reason: nil)
    }

    private func receiveLoop(ws: URLSessionWebSocketTask) {
        ws.receive { [weak self] result in
            guard let self else { return }
            switch result {
            case .success(.string(let txt)):
                if let data = txt.data(using: .utf8),
                   let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                   (obj["type"] as? String) == "init"
                {
                    self.lock.lock()
                    self.initMsg = obj
                    self.lock.unlock()
                }
                self.receiveLoop(ws: ws)
            case .success(.data(let data)):
                if data.count > 13 {
                    let kind = data[data.startIndex]
                    let payload = data.subdata(in: (data.startIndex + 13)..<data.endIndex)
                    let isPng = kind == 4 && payload.count >= 4
                        && payload[0] == 0x89 && payload[1] == 0x50
                        && payload[2] == 0x4E && payload[3] == 0x47
                    let nonBlackRatio = isPng ? Self.computeNonBlackRatio(pngData: payload) : 0.0
                    let now = UInt64(Date().timeIntervalSince1970 * 1000.0)
                    self.lock.lock()
                    self.frameCount += 1
                    if isPng {
                        self.validPngCount += 1
                        self.lastNonBlackRatio = nonBlackRatio
                    }
                    self.lastFrameBytes = payload.count
                    if self.firstFrameRttMs == 0 && now >= self.connectMs {
                        self.firstFrameRttMs = now - self.connectMs
                    }
                    self.lock.unlock()
                }
                self.receiveLoop(ws: ws)
            case .failure(let err):
                self.lock.lock()
                self.closed = true
                self.closeError = err.localizedDescription
                self.lock.unlock()
            @unknown default:
                self.receiveLoop(ws: ws)
            }
        }
    }

    func waitForFrames(minFrames: Int, timeoutSec: TimeInterval) -> [String: Any] {
        let deadline = Date().addingTimeInterval(timeoutSec)
        while Date() < deadline {
            lock.lock()
            let fc = frameCount
            let isClosed = closed
            lock.unlock()
            if fc >= minFrames || isClosed {
                break
            }
            Thread.sleep(forTimeInterval: 0.05)
        }
        lock.lock()
        defer { lock.unlock() }
        return [
            "init_received": initMsg != nil,
            "codec": initMsg?["codec"] ?? "",
            "width": initMsg?["width"] ?? 0,
            "height": initMsg?["height"] ?? 0,
            "is_mock": initMsg?["is_mock"] ?? true,
            "frames_received": frameCount,
            "valid_png_frames": validPngCount,
            "last_frame_bytes": lastFrameBytes,
            "non_black_ratio": (lastNonBlackRatio * 10000.0).rounded() / 10000.0,
            "first_frame_ms": firstFrameRttMs,
            "closed": closed,
        ]
    }

    private static func computeNonBlackRatio(pngData: Data) -> Double {
        guard let img = UIImage(data: pngData)?.cgImage else { return 0.0 }
        let sw = 160
        let sh = 100
        var rgba = [UInt8](repeating: 0, count: sw * sh * 4)
        let colorSpace = CGColorSpaceCreateDeviceRGB()
        guard let ctx = CGContext(
            data: &rgba,
            width: sw,
            height: sh,
            bitsPerComponent: 8,
            bytesPerRow: sw * 4,
            space: colorSpace,
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else { return 0.0 }
        ctx.interpolationQuality = .low
        ctx.draw(img, in: CGRect(x: 0, y: 0, width: sw, height: sh))
        var nonBlack = 0
        let total = sw * sh
        for i in 0..<total {
            let off = i * 4
            if rgba[off] > 12 || rgba[off + 1] > 12 || rgba[off + 2] > 12 {
                nonBlack += 1
            }
        }
        return Double(nonBlack) / Double(total)
    }

    func waitForCloseOrFrame(timeoutSec: TimeInterval) -> [String: Any] {
        let deadline = Date().addingTimeInterval(timeoutSec)
        while Date() < deadline {
            lock.lock()
            let done = closed || frameCount > 0 || initMsg != nil
            lock.unlock()
            if done { break }
            Thread.sleep(forTimeInterval: 0.05)
        }
        lock.lock()
        defer { lock.unlock() }
        return [
            "closed_without_frames": closed && initMsg == nil && frameCount == 0,
            "closed": closed,
            "init_received": initMsg != nil,
            "frames_received": frameCount,
            "close_error": closeError ?? "",
        ]
    }

    var isClosed: Bool {
        lock.lock()
        defer { lock.unlock() }
        return closed
    }

    func waitForTermination(timeoutSec: TimeInterval) -> Bool {
        let deadline = Date().addingTimeInterval(timeoutSec)
        while Date() < deadline {
            lock.lock()
            let isClosed = closed
            lock.unlock()
            if isClosed { return true }
            Thread.sleep(forTimeInterval: 0.03)
        }
        return false
    }
}
