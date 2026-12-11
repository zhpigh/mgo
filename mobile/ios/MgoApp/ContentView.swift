// SPDX-License-Identifier: Apache-2.0
//
// Minimal Apple iPhone Mirroring aesthetic SwiftUI shell for mgo.

import SwiftUI

struct ContentView: View {
    @ObservedObject var engine: MgoMobileEngine
    @StateObject private var readinessMonitor = IosReadinessMonitor()
    @AppStorage("mgo_ios_onboarding_seen") private var onboardingSeen: Bool = false
    @Environment(\.scenePhase) private var scenePhase

    @State private var showReadinessWizard: Bool = false
    @State private var pairingPeer: DiscoveredPeerModel? = nil
    @State private var activeSession: SessionViewModel? = nil
    @State private var activeDevice: DeviceDescriptorModel? = nil

    var body: some View {
        NavigationView {
            List {
                // Step-by-step Green-Light Readiness Badge
                Section(header: Text("连接前检查")) {
                    ReadinessBannerRow(monitor: readinessMonitor) {
                        showReadinessWizard = true
                    }
                }

                // Loopback Engine + Local C2 Self-Control Section
                Section(header: Text("Local Engine")) {
                    HStack {
                        Circle()
                            .fill(engine.isRunning ? Color.green : Color.orange)
                            .frame(width: 8, height: 8)
                        Text(engine.isRunning ? "Embedded Rust Core" : "Starting...")
                            .font(.subheadline.weight(.medium))
                        Spacer()
                        Text(engine.baseUrl.isEmpty ? "offline" : engine.baseUrl)
                            .font(.caption.monospaced())
                            .foregroundColor(.secondary)
                    }

                    Toggle(isOn: $engine.iosSelfControlEnabled) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("iOS Local Self-Control (C2)")
                                .font(.subheadline)
                            Text("Requires Developer Mode XCUITest runner on 127.0.0.1:8187")
                                .font(.caption2)
                                .foregroundColor(.secondary)
                        }
                    }
                }

                // Auto-Discovered LAN Peers (Ed25519 signed UDP beacons)
                Section(header: Text("Discovered Peers")) {
                    if engine.discoveredPeers.isEmpty {
                        Text("Listening for signed LAN beacons...")
                            .font(.caption)
                            .foregroundColor(.secondary)
                    } else {
                        ForEach(engine.discoveredPeers) { peer in
                            HStack {
                                VStack(alignment: .leading, spacing: 2) {
                                    Text(peer.displayName)
                                        .font(.subheadline.weight(.medium))
                                    Text("\(peer.platform) • \(peer.peerAddr)")
                                        .font(.caption2.monospaced())
                                        .foregroundColor(.secondary)
                                }
                                Spacer()
                                Button("Pair") {
                                    pairingPeer = peer
                                }
                                .buttonStyle(.borderedProminent)
                                .controlSize(.small)
                            }
                        }
                    }
                }

                // Ready Local & Paired Remote Devices
                Section(header: Text("Devices")) {
                    if engine.devices.isEmpty {
                        Text("No ready devices yet. Pair a peer or enable C2 runner.")
                            .font(.caption)
                            .foregroundColor(.secondary)
                    } else {
                        ForEach(engine.devices) { dev in
                            Button {
                                openMirror(for: dev)
                            } label: {
                                HStack {
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(dev.name)
                                            .font(.subheadline.weight(.medium))
                                            .foregroundColor(.primary)
                                        Text("\(dev.platform) • \(dev.state)")
                                            .font(.caption2.monospaced())
                                            .foregroundColor(.secondary)
                                    }
                                    Spacer()
                                    if dev.state == "ready" {
                                        Image(systemName: "play.display")
                                            .foregroundColor(.accentColor)
                                    } else {
                                        Image(systemName: "lock.fill")
                                            .foregroundColor(.secondary)
                                    }
                                }
                            }
                            .disabled(dev.state != "ready")
                        }
                    }
                }

                if let err = engine.lastError {
                    Section {
                        Text(err)
                            .font(.caption)
                            .foregroundColor(.red)
                    }
                }
            }
            .listStyle(.insetGrouped)
            .navigationTitle("mgo")
            .toolbar {
                ToolbarItem(placement: .navigationBarLeading) {
                    Button(action: { showReadinessWizard = true }) {
                        HStack(spacing: 4) {
                            Circle()
                                .fill(readinessMonitor.report.allGreen ? Color.green : Color.orange)
                                .frame(width: 8, height: 8)
                            Text(readinessMonitor.report.allGreen ? "已就绪" : "\(readinessMonitor.report.requiredGreenCount)/\(readinessMonitor.report.requiredTotalCount)")
                                .font(.caption.weight(.semibold))
                        }
                    }
                }
                ToolbarItem(placement: .navigationBarTrailing) {
                    Button(action: {
                        engine.refreshDiscovery()
                        readinessMonitor.refresh(engine: engine)
                    }) {
                        Image(systemName: "arrow.clockwise")
                    }
                }
            }
            .sheet(isPresented: $showReadinessWizard, onDismiss: {
                onboardingSeen = true
                readinessMonitor.refresh(engine: engine)
            }) {
                IosReadinessWizardSheet(engine: engine, monitor: readinessMonitor) {
                    onboardingSeen = true
                    showReadinessWizard = false
                }
            }
            .sheet(item: $pairingPeer) { peer in
                PairingSheetView(engine: engine, peer: peer) {
                    pairingPeer = nil
                }
            }
            .fullScreenCover(item: $activeSession) { session in
                LiveMirrorView(
                    engine: engine,
                    session: session,
                    deviceName: activeDevice?.name ?? session.deviceId
                ) {
                    engine.closeSession(sessionId: session.sessionId)
                    activeSession = nil
                    activeDevice = nil
                }
            }
        }
        .preferredColorScheme(.dark)
        .onAppear {
            readinessMonitor.refresh(engine: engine)
            if !onboardingSeen && MgoVerifyDriver.requestedMode == nil {
                showReadinessWizard = true
            }
        }
        .onChange(of: scenePhase) { newPhase in
            if newPhase == .active {
                readinessMonitor.refresh(engine: engine)
            }
        }
        .onChange(of: engine.isRunning) { _ in
            readinessMonitor.refresh(engine: engine)
        }
        .onChange(of: engine.iosSelfControlEnabled) { _ in
            readinessMonitor.refresh(engine: engine)
        }
    }

    private func openMirror(for device: DeviceDescriptorModel) {
        engine.openSession(deviceId: device.id) { result in
            switch result {
            case .success(let session):
                activeDevice = device
                activeSession = session
            case .failure(let err):
                engine.lastError = err.localizedDescription
            }
        }
    }
}

struct PairingSheetView: View {
    @ObservedObject var engine: MgoMobileEngine
    let peer: DiscoveredPeerModel
    let onDismiss: () -> Void

    @State private var pairingId: String = ""
    @State private var sixDigitCode: String = ""
    @State private var statusMessage: String? = nil
    @State private var submitting: Bool = false

    var body: some View {
        NavigationView {
            Form {
                Section(header: Text("Peer")) {
                    Text(peer.displayName)
                        .font(.headline)
                    Text(peer.peerAddr)
                        .font(.caption.monospaced())
                        .foregroundColor(.secondary)
                }

                Section(header: Text("Mutual-Consent 6-Digit Pairing")) {
                    TextField("Pairing ID (UUID)", text: $pairingId)
                        .textInputAutocapitalization(.never)
                        .autocorrectionDisabled()
                        .font(.caption.monospaced())
                    TextField("6-Digit Code", text: $sixDigitCode)
                        .keyboardType(.numberPad)
                        .font(.title3.monospaced())
                }

                Section(footer: Text("Pairing alone grants zero remote control until explicitly authorized on the target node.")) {
                    Button(submitting ? "Confirming..." : "Confirm Pairing") {
                        submitting = true
                        statusMessage = nil
                        engine.confirmPairing(peerUrl: peer.peerAddr, pairingId: pairingId, sixDigitCode: sixDigitCode) { res in
                            submitting = false
                            switch res {
                            case .success:
                                onDismiss()
                            case .failure(let err):
                                statusMessage = err.localizedDescription
                            }
                        }
                    }
                    .disabled(submitting || sixDigitCode.count != 6)
                }

                if let msg = statusMessage {
                    Section {
                        Text(msg)
                            .font(.caption)
                            .foregroundColor(.red)
                    }
                }
            }
            .navigationTitle("Pair Device")
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("Cancel", action: onDismiss)
                }
            }
        }
        .preferredColorScheme(.dark)
    }
}

struct LiveMirrorView: View {
    @ObservedObject var engine: MgoMobileEngine
    let session: SessionViewModel
    let deviceName: String
    let onClose: () -> Void

    @StateObject private var stream = MirrorStreamClient()
    @StateObject private var approvals = PendingApprovalMonitor()

    var body: some View {
        ZStack(alignment: .top) {
            Color.black.ignoresSafeArea()

            MirrorDisplayView(
                stream: stream,
                targetWidth: stream.targetWidth,
                targetHeight: stream.targetHeight
            )
            .ignoresSafeArea()

            VStack(spacing: 10) {
                HStack(spacing: 10) {
                    Button(action: onClose) {
                        Image(systemName: "xmark")
                            .font(.system(size: 13, weight: .semibold))
                            .padding(8)
                            .background(Color.black.opacity(0.65))
                            .clipShape(Circle())
                    }

                    VStack(alignment: .leading, spacing: 2) {
                        HStack(spacing: 6) {
                            Circle()
                                .fill(statusDotColor)
                                .frame(width: 7, height: 7)
                            Text(deviceName)
                                .font(.caption.weight(.semibold))
                                .lineLimit(1)
                        }
                        Text(statusSubtitle)
                            .font(.caption2.monospaced())
                            .foregroundColor(stream.terminalReason != nil ? .red : .secondary)
                            .lineLimit(1)
                    }

                    Spacer()

                    Button("Takeover") {
                        engine.humanTakeover(sessionId: session.sessionId)
                    }
                    .font(.caption.weight(.semibold))
                    .padding(.horizontal, 10)
                    .padding(.vertical, 6)
                    .background(Color.red.opacity(0.85))
                    .foregroundColor(.white)
                    .cornerRadius(8)

                    if stream.ownerKind == "human" {
                        Button("Release") {
                            engine.releaseHumanControl(sessionId: session.sessionId)
                        }
                        .font(.caption.weight(.medium))
                        .padding(.horizontal, 10)
                        .padding(.vertical, 6)
                        .background(Color.white.opacity(0.16))
                        .foregroundColor(.white)
                        .cornerRadius(8)
                    }
                }

                if let item = approvals.pending.first {
                    PendingApprovalBannerView(
                        item: item,
                        remainingSeconds: item.remainingSeconds(nowMs: approvals.nowMs),
                        queueCount: approvals.pending.count,
                        isBusy: approvals.busyPendingId == item.pendingId,
                        onApprove: { approvals.approve(item) },
                        onDismiss: { approvals.dismiss(item) }
                    )
                } else if let notice = approvals.notice {
                    HStack(spacing: 6) {
                        Image(systemName: "checkmark.shield.fill")
                            .foregroundColor(.green)
                        Text(notice)
                            .font(.caption2.weight(.medium))
                            .foregroundColor(.white)
                            .lineLimit(1)
                        Spacer()
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                    .background(Color.black.opacity(0.75))
                    .overlay(
                        RoundedRectangle(cornerRadius: 10)
                            .stroke(Color.green.opacity(0.45), lineWidth: 1)
                    )
                    .cornerRadius(10)
                }
            }
            .padding(.horizontal, 14)
            .padding(.top, 10)
        }
        .onAppear {
            stream.connect(baseUrl: engine.baseUrl, sessionId: session.sessionId)
            approvals.start(engine: engine, sessionId: session.sessionId)
        }
        .onDisappear {
            approvals.stop()
            stream.disconnect()
        }
    }

    private var statusDotColor: Color {
        if stream.terminalReason != nil { return .red }
        if stream.reconnecting { return .orange }
        return stream.connected ? .green : .gray
    }

    private var statusSubtitle: String {
        if let reason = stream.terminalReason {
            return "stopped • \(reason)"
        }
        if stream.reconnecting {
            return "reconnecting • \(stream.ownerKind) • fence \(stream.fenceEpoch)"
        }
        return "\(stream.ownerKind) • fence \(stream.fenceEpoch)"
    }
}

struct PendingApprovalBannerView: View {
    let item: PendingApprovalModel
    let remainingSeconds: Int
    let queueCount: Int
    let isBusy: Bool
    let onApprove: () -> Void
    let onDismiss: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack(spacing: 8) {
                Image(systemName: "exclamationmark.shield.fill")
                    .foregroundColor(.orange)
                    .font(.subheadline)
                Text("High-Risk Approval")
                    .font(.caption.weight(.semibold))
                    .foregroundColor(.white)
                Text(item.actionKind)
                    .font(.caption2.monospaced().weight(.semibold))
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(Color.orange.opacity(0.24))
                    .foregroundColor(.orange)
                    .cornerRadius(5)
                if queueCount > 1 {
                    Text("+\(queueCount - 1)")
                        .font(.caption2.monospaced())
                        .foregroundColor(.secondary)
                }
                Spacer()
                Text("\(remainingSeconds)s")
                    .font(.caption2.monospaced().weight(.semibold))
                    .foregroundColor(remainingSeconds <= 10 ? .red : .orange)
            }

            Text(item.displayReason)
                .font(.caption2)
                .foregroundColor(Color.white.opacity(0.86))
                .lineLimit(2)

            HStack(spacing: 8) {
                Button(action: onApprove) {
                    Text(isBusy ? "Signing..." : "Approve")
                        .font(.caption.weight(.semibold))
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 7)
                        .background(Color.green.opacity(isBusy ? 0.45 : 0.85))
                        .foregroundColor(.white)
                        .cornerRadius(8)
                }
                .disabled(isBusy || remainingSeconds <= 0)

                Button(action: onDismiss) {
                    Text("Dismiss")
                        .font(.caption.weight(.medium))
                        .padding(.horizontal, 12)
                        .padding(.vertical, 7)
                        .background(Color.white.opacity(0.14))
                        .foregroundColor(.white)
                        .cornerRadius(8)
                }
                .disabled(isBusy)
            }
        }
        .padding(12)
        .background(Color.black.opacity(0.82))
        .overlay(
            RoundedRectangle(cornerRadius: 12)
                .stroke(Color.orange.opacity(0.55), lineWidth: 1)
        )
        .cornerRadius(12)
    }
}
