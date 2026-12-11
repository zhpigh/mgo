// SPDX-License-Identifier: Apache-2.0
//
// Step-by-step "All Green Lights" Permission & Readiness Onboarding Wizard for mgo iOS.
// Mirrors crates/mgo-core/src/readiness.rs schema 1-to-1 for both humans and AI harnesses.

import Foundation
import Network
import SwiftUI
import UIKit

// MARK: - Unified Readiness Schema (matching mgo-core::readiness)

enum ReadinessLight: String, Codable, Equatable {
    case green
    case amber
    case red
}

struct IosReadinessStep: Codable, Identifiable, Equatable {
    let stepNumber: Int
    let id: String
    let title: String
    let description: String
    let light: ReadinessLight
    let required: Bool
    let actionHint: String
    let oemHint: String?
    let settingsUriOrPath: String?

    enum CodingKeys: String, CodingKey {
        case stepNumber = "step_number"
        case id, title, description, light, required
        case actionHint = "action_hint"
        case oemHint = "oem_hint"
        case settingsUriOrPath = "settings_uri_or_path"
    }
}

struct IosAiRemediation: Codable, Equatable {
    let readyForConnection: Bool
    let blockingStepIds: [String]
    let nextStepId: String?
    let nextHumanInstruction: String?
    let suggestedCommands: [String]
    let canAutoRemediate: Bool

    enum CodingKeys: String, CodingKey {
        case readyForConnection = "ready_for_connection"
        case blockingStepIds = "blocking_step_ids"
        case nextStepId = "next_step_id"
        case nextHumanInstruction = "next_human_instruction"
        case suggestedCommands = "suggested_commands"
        case canAutoRemediate = "can_auto_remediate"
    }
}

struct IosDeviceReadinessReport: Codable, Equatable {
    let schemaVersion: Int
    let platform: String
    let deviceName: String
    let manufacturer: String?
    let allGreen: Bool
    let requiredGreenCount: Int
    let requiredTotalCount: Int
    let summary: String
    let steps: [IosReadinessStep]
    let aiRemediation: IosAiRemediation

    enum CodingKeys: String, CodingKey {
        case schemaVersion = "schema_version"
        case platform
        case deviceName = "device_name"
        case manufacturer
        case allGreen = "all_green"
        case requiredGreenCount = "required_green_count"
        case requiredTotalCount = "required_total_count"
        case summary, steps
        case aiRemediation = "ai_remediation"
    }

    var nextBlockingStep: IosReadinessStep? {
        steps.first { $0.required && $0.light != .green }
    }

    func toJsonString() -> String? {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.sortedKeys]
        guard let data = try? encoder.encode(self) else { return nil }
        return String(data: data, encoding: .utf8)
    }
}

// MARK: - Live iOS Readiness Monitor (Real NWBrowser Local Network + Loopback/Runner Probes)

/// Thread-safe holder for the active `NWBrowser` and its bounded timeout work item so
/// `deinit` (which may run off-main) can tear down probes without capturing `self` or racing.
private final class LocalNetProbeBox {
    private let lock = NSLock()
    private var browser: NWBrowser?
    private var timeoutWorkItem: DispatchWorkItem?

    func replace(browser newBrowser: NWBrowser?, timeout newTimeout: DispatchWorkItem?) {
        let (oldBrowser, oldTimeout): (NWBrowser?, DispatchWorkItem?) = {
            lock.lock()
            defer { lock.unlock() }
            let b = browser
            let t = timeoutWorkItem
            browser = newBrowser
            timeoutWorkItem = newTimeout
            return (b, t)
        }()
        oldTimeout?.cancel()
        oldBrowser?.cancel()
    }

    func setTimeout(_ newTimeout: DispatchWorkItem?) {
        let oldTimeout: DispatchWorkItem? = {
            lock.lock()
            defer { lock.unlock() }
            let t = timeoutWorkItem
            timeoutWorkItem = newTimeout
            return t
        }()
        oldTimeout?.cancel()
    }

    func cancelAll() {
        replace(browser: nil, timeout: nil)
    }

    deinit {
        cancelAll()
    }
}

final class IosReadinessMonitor: ObservableObject {
    private static let trustConfirmedKey = "mgo_ios_trust_computer_confirmed"
    private static let devModeConfirmedKey = "mgo_ios_developer_mode_confirmed"

    @Published private(set) var report: IosDeviceReadinessReport
    @Published private(set) var isChecking: Bool = false
    @Published var usbTrustConfirmed: Bool {
        didSet {
            UserDefaults.standard.set(usbTrustConfirmed, forKey: Self.trustConfirmedKey)
            rebuildReport()
        }
    }
    @Published var developerModeConfirmed: Bool {
        didSet {
            UserDefaults.standard.set(developerModeConfirmed, forKey: Self.devModeConfirmedKey)
            rebuildReport()
        }
    }

    private var usbPowerAttached: Bool = false
    private var localNetworkGranted: Bool? = nil
    private var loopbackCoreHealthy: Bool = false
    private var runnerHealthy: Bool = false
    private var engineRunning: Bool = false
    private var iosSelfControlEnabled: Bool = false
    private var hasReadyDeviceOrPeer: Bool = false
    private var hasDiscoveredLanPeer: Bool = false

    private var probeGeneration: UInt64 = 0
    private let probeBox = LocalNetProbeBox()

    private static let loopbackSession: URLSession = {
        let cfg = URLSessionConfiguration.ephemeral
        cfg.connectionProxyDictionary = [:]
        cfg.timeoutIntervalForRequest = 1.5
        cfg.timeoutIntervalForResource = 2.0
        return URLSession(configuration: cfg)
    }()

    init() {
        let savedTrust = UserDefaults.standard.bool(forKey: Self.trustConfirmedKey)
        let savedDevMode = UserDefaults.standard.bool(forKey: Self.devModeConfirmedKey)
        self.usbTrustConfirmed = savedTrust
        self.developerModeConfirmed = savedDevMode
        self.report = Self.buildReport(
            deviceName: UIDevice.current.name,
            usbTrustedOrConnected: savedTrust,
            usbPowerAttached: false,
            developerModeEnabled: savedDevMode,
            localNetworkGranted: nil,
            embeddedCoreRunning: false,
            loopbackCoreHealthy: false,
            iosSelfControlEnabled: false,
            runnerHealthy: false,
            hasReadyDeviceOrPeer: false
        )
    }

    deinit {
        // NEVER capture `self` in deinit; LocalNetProbeBox cancels browser & timer synchronously.
        probeBox.cancelAll()
    }

    func refresh(engine: MgoMobileEngine) {
        if !Thread.isMainThread {
            DispatchQueue.main.async { [weak self] in
                self?.refresh(engine: engine)
            }
            return
        }

        probeGeneration &+= 1
        let gen = probeGeneration

        isChecking = true
        UIDevice.current.isBatteryMonitoringEnabled = true
        let battState = UIDevice.current.batteryState
        usbPowerAttached = (battState == .charging || battState == .full)
        engineRunning = engine.isRunning
        iosSelfControlEnabled = engine.iosSelfControlEnabled
        hasDiscoveredLanPeer = !engine.discoveredPeers.isEmpty || !engine.pairedPeers.isEmpty
        hasReadyDeviceOrPeer = engine.devices.contains { $0.state == "ready" } || !engine.pairedPeers.isEmpty

        if hasDiscoveredLanPeer {
            localNetworkGranted = true
        } else {
            // Reset any prior denied/stale state before re-probing so returning from iOS
            // Settings after granting Local Network permission transitions Step 3 to Green.
            localNetworkGranted = nil
        }
        rebuildReport()

        let baseUrl = engine.baseUrl
        probeLoopbackHealth(baseUrl: baseUrl, generation: gen)
        probeRunnerHealth(generation: gen)
        probeLocalNetworkPermission(generation: gen)
    }

    func openAppSettings() {
        guard let url = URL(string: UIApplication.openSettingsURLString) else { return }
        UIApplication.shared.open(url, options: [:], completionHandler: nil)
    }

    private func probeLoopbackHealth(baseUrl: String, generation gen: UInt64) {
        guard !baseUrl.isEmpty, let url = URL(string: "\(baseUrl)/api/v2/health") else {
            DispatchQueue.main.async { [weak self] in
                guard let self, self.probeGeneration == gen else { return }
                self.loopbackCoreHealthy = false
                self.rebuildReport()
            }
            return
        }
        var req = URLRequest(url: url)
        req.httpMethod = "GET"
        Self.loopbackSession.dataTask(with: req) { [weak self] _, resp, _ in
            let ok = (resp as? HTTPURLResponse).map { (200..<300).contains($0.statusCode) } ?? false
            DispatchQueue.main.async {
                guard let self, self.probeGeneration == gen else { return }
                self.loopbackCoreHealthy = ok
                self.rebuildReport()
            }
        }.resume()
    }

    private func probeRunnerHealth(generation gen: UInt64) {
        guard let url = URL(string: "http://127.0.0.1:8187/health") else { return }
        var req = URLRequest(url: url)
        req.httpMethod = "GET"
        Self.loopbackSession.dataTask(with: req) { [weak self] _, resp, _ in
            let ok = (resp as? HTTPURLResponse).map { (200..<300).contains($0.statusCode) } ?? false
            DispatchQueue.main.async {
                guard let self, self.probeGeneration == gen else { return }
                self.runnerHealthy = ok
                if ok && !self.developerModeConfirmed {
                    // Reachable loopback XCUITest runner proves Developer Mode is active.
                    self.developerModeConfirmed = true
                }
                self.rebuildReport()
            }
        }.resume()
    }

    /// Real iOS Local Network permission probe using `NWBrowser` on `_mgo._tcp`.
    /// All browser callbacks, state mutations, and timeout scheduling are strictly serialized
    /// on `DispatchQueue.main` (backed by `LocalNetProbeBox` for thread-safe teardown).
    /// Distinguishes granted vs `kDNSServiceErr_PolicyDenied` (-65570) / `EPERM`.
    private func probeLocalNetworkPermission(generation gen: UInt64) {
        assert(Thread.isMainThread)
        probeBox.cancelAll()

        if hasDiscoveredLanPeer {
            localNetworkGranted = true
            isChecking = false
            rebuildReport()
            return
        }

        let params = NWParameters()
        params.includePeerToPeer = true
        let browser = NWBrowser(for: .bonjour(type: "_mgo._tcp", domain: nil), using: params)

        // Bounded fallback timeout so UI never stays stuck in probing state.
        let fallback = DispatchWorkItem { [weak self] in
            guard let self, self.probeGeneration == gen else { return }
            self.isChecking = false
            self.probeBox.cancelAll()
            self.rebuildReport()
        }
        probeBox.replace(browser: browser, timeout: fallback)

        browser.stateUpdateHandler = { [weak self] newState in
            guard let self, self.probeGeneration == gen else { return }
            switch newState {
            case .ready:
                // Wait briefly after .ready so iOS can emit PolicyDenied if user declined.
                let settle = DispatchWorkItem { [weak self] in
                    guard let self, self.probeGeneration == gen else { return }
                    if self.localNetworkGranted != false {
                        self.localNetworkGranted = true
                    }
                    self.isChecking = false
                    self.probeBox.cancelAll()
                    self.rebuildReport()
                }
                self.probeBox.setTimeout(settle)
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.8, execute: settle)

            case .waiting(let err), .failed(let err):
                let denied = Self.isLocalNetworkPolicyDenied(err)
                if denied {
                    self.localNetworkGranted = false
                }
                self.isChecking = false
                self.probeBox.cancelAll()
                self.rebuildReport()

            default:
                break
            }
        }

        browser.browseResultsChangedHandler = { [weak self] _, _ in
            guard let self, self.probeGeneration == gen else { return }
            self.localNetworkGranted = true
            self.isChecking = false
            self.probeBox.cancelAll()
            self.rebuildReport()
        }

        browser.start(queue: .main)
        DispatchQueue.main.asyncAfter(deadline: .now() + 3.0, execute: fallback)
    }

    private static func isLocalNetworkPolicyDenied(_ error: NWError) -> Bool {
        switch error {
        case .dns(let dnsCode):
            // kDNSServiceErr_PolicyDenied == -65570
            return Int(dnsCode) == -65570
        case .posix(let posixCode):
            return posixCode == .EPERM || posixCode == .EACCES
        default:
            return false
        }
    }

    private func rebuildReport() {
        let trustReady = usbTrustConfirmed || hasReadyDeviceOrPeer
        let devReady = developerModeConfirmed || runnerHealthy
        report = Self.buildReport(
            deviceName: UIDevice.current.name,
            usbTrustedOrConnected: trustReady,
            usbPowerAttached: usbPowerAttached,
            developerModeEnabled: devReady,
            localNetworkGranted: localNetworkGranted,
            embeddedCoreRunning: engineRunning,
            loopbackCoreHealthy: loopbackCoreHealthy,
            iosSelfControlEnabled: iosSelfControlEnabled,
            runnerHealthy: runnerHealthy,
            hasReadyDeviceOrPeer: hasReadyDeviceOrPeer
        )
    }

    private static func buildReport(
        deviceName: String,
        usbTrustedOrConnected: Bool,
        usbPowerAttached: Bool,
        developerModeEnabled: Bool,
        localNetworkGranted: Bool?,
        embeddedCoreRunning: Bool,
        loopbackCoreHealthy: Bool,
        iosSelfControlEnabled: Bool,
        runnerHealthy: Bool,
        hasReadyDeviceOrPeer: Bool
    ) -> IosDeviceReadinessReport {
        let step1Light: ReadinessLight
        let step1Desc: String
        if usbTrustedOrConnected {
            step1Light = .green
            step1Desc = usbPowerAttached
                ? "已检测到数据线供电并确认信任此电脑。"
                : "已确认信任此电脑，连上 USB 即可稳定通信。"
        } else if usbPowerAttached {
            step1Light = .amber
            step1Desc = "已检测到充电/数据线连接，请在系统弹窗点击「信任此电脑」后确认。"
        } else {
            step1Light = .red
            step1Desc = "用数据线连接电脑后，在 iPhone 弹窗点击「信任」并输入锁屏密码。"
        }

        let step2Light: ReadinessLight = developerModeEnabled ? .green : .red
        let step2Desc = developerModeEnabled
            ? (runnerHealthy ? "已探测到 Runner 通道，iOS 开发者模式已开启。" : "已确认开启 iOS 开发者模式。")
            : "前往「设置 → 隐私与安全性 → 开发者模式」开启并按提示重启。"

        let step3Light: ReadinessLight
        let step3Desc: String
        switch localNetworkGranted {
        case .some(true):
            step3Light = .green
            step3Desc = "本地网络权限已授予，支持局域网自动发现与低延迟配对。"
        case .some(false):
            step3Light = .red
            step3Desc = "本地网络权限未开启，请前往「设置 → mgo → 本地网络」打开开关。"
        case .none:
            step3Light = .amber
            step3Desc = "正在通过 NWBrowser 探测本地网络权限，请在系统弹窗点击「允许」。"
        }

        let channelReady: Bool
        if iosSelfControlEnabled {
            channelReady = loopbackCoreHealthy && (runnerHealthy || hasReadyDeviceOrPeer)
        } else {
            channelReady = embeddedCoreRunning && loopbackCoreHealthy
        }
        let step4Light: ReadinessLight
        let step4Desc: String
        if channelReady {
            step4Light = .green
            step4Desc = runnerHealthy
                ? "mgo 本机 Rust 核心与 127.0.0.1:8187 Runner 通道均已就绪。"
                : "mgo 本机控制核心环回自检通过，可与电脑及 AI 协同。"
        } else if embeddedCoreRunning {
            step4Light = .amber
            step4Desc = iosSelfControlEnabled
                ? "mgo 核心已启动，等待本机 XCUITest Runner (127.0.0.1:8187) 就绪。"
                : "mgo 核心已启动，正在等待环回健康探测响应..."
        } else {
            step4Light = .red
            step4Desc = "mgo 本机控制核心尚未就绪，请点击刷新自检。"
        }

        let steps: [IosReadinessStep] = [
            IosReadinessStep(
                stepNumber: 1,
                id: "trust_computer_usb",
                title: "信任此电脑并保持 USB 连接",
                description: step1Desc,
                light: step1Light,
                required: true,
                actionHint: "用 USB 连接电脑并在弹窗点击「信任此电脑」",
                oemHint: nil,
                settingsUriOrPath: "Settings -> General -> Transfer or Reset"
            ),
            IosReadinessStep(
                stepNumber: 2,
                id: "developer_mode",
                title: "开启 iOS「开发者模式」",
                description: step2Desc,
                light: step2Light,
                required: true,
                actionHint: "前往「设置 → 隐私与安全性 → 开发者模式」开启",
                oemHint: nil,
                settingsUriOrPath: "App-Prefs:Privacy&path=DEVELOPER_MODE"
            ),
            IosReadinessStep(
                stepNumber: 3,
                id: "local_network_permission",
                title: "允许「本地网络」权限",
                description: step3Desc,
                light: step3Light,
                required: true,
                actionHint: "前往「设置 → mgo → 本地网络」打开开关",
                oemHint: nil,
                settingsUriOrPath: "app-settings:"
            ),
            IosReadinessStep(
                stepNumber: 4,
                id: "runner_and_bridge_ready",
                title: "mgo 控制服务 / Runner 通道就绪",
                description: step4Desc,
                light: step4Light,
                required: true,
                actionHint: "点击立即自检确认 mgo 本机控制核心或 Runner 通道在线",
                oemHint: nil,
                settingsUriOrPath: "http://127.0.0.1:8187/health"
            )
        ]

        let requiredSteps = steps.filter { $0.required }
        let greenCount = requiredSteps.filter { $0.light == .green }.count
        let totalCount = requiredSteps.count
        let allGreen = totalCount > 0 && greenCount == totalCount
        let blocking = requiredSteps.filter { $0.light != .green }
        let next = blocking.first
        let summary = allGreen
            ? "全部绿灯 · 已就绪，现在可以连接电脑与 AI 协同"
            : "连接电脑前准备：已就绪 \(greenCount)/\(totalCount)"

        let remediation = IosAiRemediation(
            readyForConnection: allGreen,
            blockingStepIds: blocking.map { $0.id },
            nextStepId: next?.id,
            nextHumanInstruction: next.map { "Step \($0.stepNumber) (\($0.title)): \($0.actionHint)" },
            suggestedCommands: ["xcrun devicectl list devices", "mgo doctor --json"],
            canAutoRemediate: false
        )

        return IosDeviceReadinessReport(
            schemaVersion: 1,
            platform: "ios",
            deviceName: deviceName,
            manufacturer: "Apple",
            allGreen: allGreen,
            requiredGreenCount: greenCount,
            requiredTotalCount: totalCount,
            summary: summary,
            steps: steps,
            aiRemediation: remediation
        )
    }
}

// MARK: - Compact Readiness Status Banner (Embedded at top of ContentView)

struct ReadinessBannerRow: View {
    @ObservedObject var monitor: IosReadinessMonitor
    let onOpenWizard: () -> Void

    var body: some View {
        Button(action: onOpenWizard) {
            HStack(spacing: 12) {
                ZStack {
                    Circle()
                        .fill(bannerColor.opacity(0.22))
                        .frame(width: 34, height: 34)
                    Image(systemName: monitor.report.allGreen ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                        .foregroundColor(bannerColor)
                        .font(.system(size: 16, weight: .semibold))
                }

                VStack(alignment: .leading, spacing: 3) {
                    Text(monitor.report.allGreen
                        ? "全部绿灯 · 已就绪"
                        : "连接电脑前准备：已就绪 \(monitor.report.requiredGreenCount)/\(monitor.report.requiredTotalCount)")
                        .font(.subheadline.weight(.semibold))
                        .foregroundColor(.white)

                    if let next = monitor.report.nextBlockingStep {
                        Text("下一步：Step \(next.stepNumber) \(next.title)")
                            .font(.caption)
                            .foregroundColor(.secondary)
                            .lineLimit(1)
                    } else {
                        Text("现在可以连接电脑与 AI 协同")
                            .font(.caption)
                            .foregroundColor(Color.green.opacity(0.9))
                            .lineLimit(1)
                    }
                }

                Spacer()

                Image(systemName: "chevron.right")
                    .font(.caption.weight(.semibold))
                    .foregroundColor(.secondary)
            }
            .padding(.vertical, 6)
        }
    }

    private var bannerColor: Color {
        monitor.report.allGreen ? .green : .orange
    }
}

// MARK: - Full Step-by-Step Green-Light Onboarding Wizard Sheet

struct IosReadinessWizardSheet: View {
    @ObservedObject var engine: MgoMobileEngine
    @ObservedObject var monitor: IosReadinessMonitor
    let onDismiss: () -> Void

    @Environment(\.scenePhase) private var scenePhase

    var body: some View {
        NavigationView {
            ScrollView {
                VStack(spacing: 14) {
                    headerBanner

                    ForEach(monitor.report.steps) { step in
                        stepCard(step)
                    }

                    Button(action: onDismiss) {
                        Text(monitor.report.allGreen ? "开始使用 mgo" : "稍后配置，先进入主界面")
                            .font(.subheadline.weight(.semibold))
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 13)
                            .background(monitor.report.allGreen ? Color.green : Color.white.opacity(0.12))
                            .foregroundColor(.white)
                            .cornerRadius(12)
                    }
                    .padding(.top, 6)
                }
                .padding(16)
            }
            .background(Color(red: 0.05, green: 0.06, blue: 0.08).ignoresSafeArea())
            .navigationTitle("连接前检查 · 一路绿灯")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .navigationBarLeading) {
                    Button("关闭", action: onDismiss)
                }
                ToolbarItem(placement: .navigationBarTrailing) {
                    Button(action: { monitor.refresh(engine: engine) }) {
                        if monitor.isChecking {
                            ProgressView()
                                .controlSize(.small)
                        } else {
                            Image(systemName: "arrow.clockwise")
                        }
                    }
                }
            }
        }
        .preferredColorScheme(.dark)
        .onAppear {
            monitor.refresh(engine: engine)
        }
        .onChange(of: scenePhase) { newPhase in
            if newPhase == .active {
                monitor.refresh(engine: engine)
            }
        }
    }

    private var headerBanner: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 8) {
                Image(systemName: monitor.report.allGreen ? "checkmark.seal.fill" : "circle.lefthalf.filled")
                    .foregroundColor(monitor.report.allGreen ? .green : .orange)
                    .font(.headline)
                Text(monitor.report.allGreen
                    ? "全部绿灯 · 已就绪，现在可以连接电脑与 AI 协同"
                    : "连接电脑前准备：已就绪 \(monitor.report.requiredGreenCount)/\(monitor.report.requiredTotalCount)")
                    .font(.subheadline.weight(.bold))
                    .foregroundColor(.white)
            }

            Text(monitor.report.allGreen
                ? "\(monitor.report.deviceName) · 所有必需项已通过检测"
                : "完成以下步骤后返回 mgo，系统将自动重新检测并亮绿灯。")
                .font(.caption)
                .foregroundColor(monitor.report.allGreen ? Color.green.opacity(0.85) : Color.white.opacity(0.75))
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(14)
        .background(
            RoundedRectangle(cornerRadius: 14)
                .fill(monitor.report.allGreen ? Color.green.opacity(0.18) : Color.orange.opacity(0.15))
        )
        .overlay(
            RoundedRectangle(cornerRadius: 14)
                .stroke(monitor.report.allGreen ? Color.green.opacity(0.65) : Color.orange.opacity(0.55), lineWidth: 1)
        )
    }

    private func stepCard(_ step: IosReadinessStep) -> some View {
        let accent = lightColor(step.light)

        return VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 10) {
                ZStack {
                    Circle()
                        .fill(accent.opacity(0.22))
                        .frame(width: 28, height: 28)
                    if step.light == .green {
                        Image(systemName: "checkmark")
                            .font(.caption.weight(.bold))
                            .foregroundColor(.green)
                    } else {
                        Text("\(step.stepNumber)")
                            .font(.caption.weight(.bold))
                            .foregroundColor(accent)
                    }
                }

                Text(step.title)
                    .font(.subheadline.weight(.semibold))
                    .foregroundColor(.white)

                Spacer()

                HStack(spacing: 4) {
                    Circle()
                        .fill(accent)
                        .frame(width: 7, height: 7)
                    Text(lightLabel(step.light))
                        .font(.caption2.weight(.semibold))
                        .foregroundColor(accent)
                }
            }

            Text(step.description)
                .font(.caption)
                .foregroundColor(Color.white.opacity(0.78))
                .padding(.leading, 38)

            HStack(spacing: 8) {
                stepActionButtons(step)
            }
            .padding(.leading, 38)
        }
        .padding(14)
        .background(
            RoundedRectangle(cornerRadius: 14)
                .fill(Color.white.opacity(0.05))
        )
        .overlay(
            RoundedRectangle(cornerRadius: 14)
                .stroke(accent.opacity(0.45), lineWidth: 1)
        )
    }

    @ViewBuilder
    private func stepActionButtons(_ step: IosReadinessStep) -> some View {
        switch step.id {
        case "trust_computer_usb":
            Button(monitor.usbTrustConfirmed ? "已确认信任 ✓" : "我已点击信任此电脑") {
                monitor.usbTrustConfirmed.toggle()
            }
            .font(.caption.weight(.semibold))
            .buttonStyle(.borderedProminent)
            .tint(monitor.usbTrustConfirmed ? .green : .blue)
            .controlSize(.small)

        case "developer_mode":
            Button("去系统设置") {
                monitor.openAppSettings()
            }
            .font(.caption.weight(.semibold))
            .buttonStyle(.borderedProminent)
            .tint(.blue)
            .controlSize(.small)

            Button(monitor.developerModeConfirmed ? "已开启 ✓" : "我已开启") {
                monitor.developerModeConfirmed.toggle()
            }
            .font(.caption.weight(.medium))
            .buttonStyle(.bordered)
            .tint(monitor.developerModeConfirmed ? .green : .gray)
            .controlSize(.small)

        case "local_network_permission":
            Button("去开启本地网络") {
                monitor.openAppSettings()
            }
            .font(.caption.weight(.semibold))
            .buttonStyle(.borderedProminent)
            .tint(step.light == .green ? .gray : .blue)
            .controlSize(.small)

            Button("重新探测") {
                monitor.refresh(engine: engine)
            }
            .font(.caption.weight(.medium))
            .buttonStyle(.bordered)
            .controlSize(.small)

        default:
            Button("立即自检") {
                engine.refreshDiscovery()
                monitor.refresh(engine: engine)
            }
            .font(.caption.weight(.semibold))
            .buttonStyle(.borderedProminent)
            .tint(step.light == .green ? .green : .blue)
            .controlSize(.small)
        }
    }

    private func lightColor(_ light: ReadinessLight) -> Color {
        switch light {
        case .green: return .green
        case .amber: return .orange
        case .red: return .red
        }
    }

    private func lightLabel(_ light: ReadinessLight) -> String {
        switch light {
        case .green: return "已就绪"
        case .amber: return "检测中 / 待确认"
        case .red: return "待开启"
        }
    }
}
