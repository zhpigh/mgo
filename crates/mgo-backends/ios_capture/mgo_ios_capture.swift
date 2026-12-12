// Clean-room MIT/Apache-2.0 macOS CoreMediaIO + AVFoundation + VideoToolbox
// USB live screen capture helper for mgo iOS backend.
//
// Wire framing on stdout (all multi-byte integers big-endian):
//   [kind: u8][width: u32][height: u32][timestamp_ms: u64][payload_len: u32][payload...]
//   kind:
//     1 = H.264 Annex-B SPS/PPS parameter sets
//     2 = H.264 Annex-B IDR keyframe
//     3 = H.264 Annex-B delta frame
//     4 = PNG snapshot (emitted for --once-png or on "SNAP\n" stdin command)
//
// Stdin commands (streaming mode):
//   SNAP\n     -> emit a fresh PNG snapshot (kind = 4)
//   KEYFRAME\n -> force an immediate SPS/PPS + IDR keyframe (kind = 1, 2)
//   QUIT\n     -> stop AVCaptureSession cleanly and exit(0)
//
// Zero pixel data is persisted to disk.
import AVFoundation
import CoreImage
import CoreMedia
import CoreMediaIO
import CoreVideo
import Foundation
import ImageIO
import UniformTypeIdentifiers
import VideoToolbox

private let stdoutLock = NSLock()
private let stdoutHandle = FileHandle.standardOutput
private let shutdownQueue = DispatchQueue(label: "com.mgo.ioscapture.shutdown", qos: .userInitiated)
private var activeCaptureSession: AVCaptureSession?
private var activeAudioPreviewOutput: AVCaptureAudioPreviewOutput?

private func setActiveCaptureSession(
    _ session: AVCaptureSession,
    audioPreview: AVCaptureAudioPreviewOutput? = nil
) {
    shutdownQueue.sync {
        activeCaptureSession = session
        activeAudioPreviewOutput = audioPreview
    }
}

private func cleanShutdown(code: Int32 = 0) -> Never {
    // Serialize all concurrent shutdown triggers (QUIT, stdin EOF, stdout EPIPE, SIGTERM/SIGINT)
    // so the first caller completes `session.stopRunning()` before invoking `exit(code)`, and
    // any concurrent caller waits on `shutdownQueue` rather than exiting mid-teardown.
    shutdownQueue.sync {
        if let audio = activeAudioPreviewOutput {
            audio.volume = 0.0
        }
        if let sess = activeCaptureSession {
            if sess.isRunning {
                sess.stopRunning()
            }
            if let audio = activeAudioPreviewOutput, sess.outputs.contains(audio) {
                sess.removeOutput(audio)
            }
        }
        activeAudioPreviewOutput = nil
        exit(code)
    }
}

private func writeFrame(kind: UInt8, width: UInt32, height: UInt32, timestampMs: UInt64, payload: Data) {
    var packet = Data(capacity: 21 + payload.count)
    packet.append(kind)
    var wBE = width.bigEndian
    var hBE = height.bigEndian
    var tsBE = timestampMs.bigEndian
    var lenBE = UInt32(payload.count).bigEndian
    withUnsafeBytes(of: &wBE) { packet.append(contentsOf: $0) }
    withUnsafeBytes(of: &hBE) { packet.append(contentsOf: $0) }
    withUnsafeBytes(of: &tsBE) { packet.append(contentsOf: $0) }
    withUnsafeBytes(of: &lenBE) { packet.append(contentsOf: $0) }
    packet.append(payload)

    stdoutLock.lock()
    var writeFailed = false
    do {
        try stdoutHandle.write(contentsOf: packet)
    } catch {
        writeFailed = true
    }
    stdoutLock.unlock()

    if writeFailed {
        // Parent closed stdout pipe; tear down CoreMediaIO cleanly outside stdoutLock.
        cleanShutdown(code: 0)
    }
}

/// Wall-clock Unix epoch timestamp (ms) used strictly for wire packet metadata.
private func nowMs() -> UInt64 {
    UInt64(Date().timeIntervalSince1970 * 1000.0)
}

/// Strictly monotonic host-uptime timestamp (ms) used exclusively for VideoToolbox PTS.
private func monotonicPtsMs() -> Int64 {
    Int64(DispatchTime.now().uptimeNanoseconds / 1_000_000)
}

private func enableIosScreenCaptureDevices() -> OSStatus {
    var prop = CMIOObjectPropertyAddress(
        mSelector: CMIOObjectPropertySelector(kCMIOHardwarePropertyAllowScreenCaptureDevices),
        mScope: CMIOObjectPropertyScope(kCMIOObjectPropertyScopeGlobal),
        mElement: CMIOObjectPropertyElement(kCMIOObjectPropertyElementMain)
    )
    var allow: UInt32 = 1
    return CMIOObjectSetPropertyData(
        CMIOObjectID(kCMIOObjectSystemObject),
        &prop,
        0,
        nil,
        UInt32(MemoryLayout<UInt32>.size),
        &allow
    )
}

private func cameraAuthStatusLabel() -> String {
    switch AVCaptureDevice.authorizationStatus(for: .video) {
    case .authorized:
        return "authorized"
    case .denied:
        return "denied"
    case .restricted:
        return "restricted"
    case .notDetermined:
        return "not_determined"
    @unknown default:
        return "unknown"
    }
}

private func normalizeUdid(_ raw: String) -> String {
    raw.lowercased().filter { $0 != "-" && !$0.isWhitespace }
}

private func isContinuityCamera(_ dev: AVCaptureDevice) -> Bool {
    if #available(macOS 14.0, *) {
        if dev.deviceType == .continuityCamera {
            return true
        }
    }
    let model = dev.modelID
    return (model.hasPrefix("iPhone") || model.hasPrefix("iPad")) && !dev.hasMediaType(.muxed)
}

private func matchesIosScreenUdid(_ dev: AVCaptureDevice, targetUdid: String, targetNorm: String) -> Bool {
    if isContinuityCamera(dev) {
        return false
    }
    if dev.uniqueID.caseInsensitiveCompare(targetUdid) == .orderedSame {
        return true
    }
    return !targetNorm.isEmpty && normalizeUdid(dev.uniqueID) == targetNorm
}

private func formatDiscoveryDiagnostics(
    udid: String,
    timeoutSec: Double,
    cmioStatus: OSStatus,
    devices: [AVCaptureDevice]
) -> String {
    let auth = cameraAuthStatusLabel()
    let muxedCount = devices.filter { $0.hasMediaType(.muxed) }.count
    let continuitySeen = devices.contains { isContinuityCamera($0) }
    return String(
        format: "mgo-ios-capture: iOS USB screen capture device not found for udid %@ after %.1fs (camera_auth=%@, cmio_allow=%d, external_devices=%d, muxed_devices=%d, continuity_camera_seen=%@; ensure iPhone is physically attached via USB, unlocked, and not exclusively held by iPhone Mirroring/QuickTime)",
        udid,
        timeoutSec,
        auth,
        Int(cmioStatus),
        devices.count,
        muxedCount,
        continuitySeen ? "true" : "false"
    )
}

private func waitForDevice(
    udid: String,
    timeoutSec: Double,
    cmioStatus: OSStatus
) -> (AVCaptureDevice?, String) {
    // Keep a DiscoverySession alive while pumping CFRunLoop so CoreMediaIO delivers
    // asynchronous USB iOS screen-capture device arrivals on macOS 15+.
    let discovery = AVCaptureDevice.DiscoverySession(
        deviceTypes: [.external],
        mediaType: nil,
        position: .unspecified
    )
    let targetNorm = normalizeUdid(udid)
    let findMatch: () -> AVCaptureDevice? = {
        if let dev = AVCaptureDevice(uniqueID: udid),
           matchesIosScreenUdid(dev, targetUdid: udid, targetNorm: targetNorm)
        {
            return dev
        }
        return discovery.devices.first(where: {
            matchesIosScreenUdid($0, targetUdid: udid, targetNorm: targetNorm)
        })
    }

    let deadline = Date(timeIntervalSinceNow: timeoutSec)
    while Date() < deadline {
        if let dev = findMatch() {
            return (dev, "")
        }
        _ = CFRunLoopRunInMode(.defaultMode, 0.08, false)
    }
    if let dev = findMatch() {
        return (dev, "")
    }
    let diag = formatDiscoveryDiagnostics(
        udid: udid,
        timeoutSec: timeoutSec,
        cmioStatus: cmioStatus,
        devices: discovery.devices
    )
    return (nil, diag)
}

private func encodePixelBufferToPng(_ pixelBuffer: CVPixelBuffer, ciContext: CIContext) -> Data? {
    let ciImage = CIImage(cvPixelBuffer: pixelBuffer)
    let rect = CGRect(
        x: 0,
        y: 0,
        width: CVPixelBufferGetWidth(pixelBuffer),
        height: CVPixelBufferGetHeight(pixelBuffer)
    )
    guard let cgImage = ciContext.createCGImage(ciImage, from: rect) else {
        return nil
    }
    let out = NSMutableData()
    guard let dest = CGImageDestinationCreateWithData(
        out as CFMutableData,
        UTType.png.identifier as CFString,
        1,
        nil
    ) else {
        return nil
    }
    CGImageDestinationAddImage(dest, cgImage, nil)
    guard CGImageDestinationFinalize(dest) else {
        return nil
    }
    return out as Data
}

private final class H264Encoder {
    private let targetFps: Int32
    private var session: VTCompressionSession?
    private var configuredWidth: Int32 = 0
    private var configuredHeight: Int32 = 0
    private var frameIndex: Int64 = 0
    private var lastPtsMs: Int64 = -1

    // Guarded by `configLock` because `encode`/`resetSession` run on `encodeQueue` while
    // VideoToolbox invokes `handleEncodedSample` on its own asynchronous callback thread.
    private let configLock = NSLock()
    private var lastConfig: Data?
    private var forceNextConfig = false

    init(targetFps: Double) {
        self.targetFps = max(1, min(60, Int32(targetFps.rounded())))
    }

    func encode(
        pixelBuffer: CVPixelBuffer,
        width: Int32,
        height: Int32,
        forceKeyframe: Bool = false,
        forceEmitConfig: Bool = false
    ) {
        if session == nil || configuredWidth != width || configuredHeight != height {
            resetSession(width: width, height: height)
        }
        guard let session = session else { return }

        // Single strictly-monotonic host-uptime PTS timeline (never mixed with Unix epoch).
        let rawPtsMs = monotonicPtsMs()
        let safePtsMs = rawPtsMs > lastPtsMs ? rawPtsMs : (lastPtsMs + 1)
        lastPtsMs = safePtsMs
        let safePts = CMTime(value: safePtsMs, timescale: 1000)

        let keyframeInterval = Int64(max(60, targetFps * 2))
        let shouldForceKey = forceKeyframe || (frameIndex % keyframeInterval == 0)
        if forceEmitConfig {
            configLock.lock()
            forceNextConfig = true
            configLock.unlock()
        }

        var flags = VTEncodeInfoFlags()
        var frameProps: CFDictionary? = nil
        if shouldForceKey {
            let dict: [CFString: Any] = [kVTEncodeFrameOptionKey_ForceKeyFrame: true]
            frameProps = dict as CFDictionary
        }
        frameIndex += 1

        let w = UInt32(width)
        let h = UInt32(height)
        let status = VTCompressionSessionEncodeFrame(
            session,
            imageBuffer: pixelBuffer,
            presentationTimeStamp: safePts,
            duration: .invalid,
            frameProperties: frameProps,
            infoFlagsOut: &flags
        ) { [weak self] status, _, sampleBuffer in
            guard status == noErr, let sampleBuffer = sampleBuffer, let self = self else { return }
            self.handleEncodedSample(sampleBuffer, width: w, height: h)
        }
        if status != noErr {
            fputs("mgo-ios-capture: VTCompressionSessionEncodeFrame error \(status)\n", stderr)
        } else if shouldForceKey {
            // Flush initial and forced IDR keyframes immediately so viewers never wait on encoder buffering.
            VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: safePts)
        }
    }

    private func resetSession(width: Int32, height: Int32) {
        if let old = session {
            VTCompressionSessionInvalidate(old)
        }
        session = nil
        configuredWidth = width
        configuredHeight = height
        frameIndex = 0
        configLock.lock()
        lastConfig = nil
        forceNextConfig = true
        configLock.unlock()

        var newSession: VTCompressionSession?
        let status = VTCompressionSessionCreate(
            allocator: kCFAllocatorDefault,
            width: width,
            height: height,
            codecType: kCMVideoCodecType_H264,
            encoderSpecification: nil,
            imageBufferAttributes: nil,
            compressedDataAllocator: nil,
            outputCallback: nil,
            refcon: nil,
            compressionSessionOut: &newSession
        )
        guard status == noErr, let s = newSession else {
            fputs("mgo-ios-capture: VTCompressionSessionCreate failed \(status)\n", stderr)
            return
        }

        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_MaxFrameDelayCount, value: 0 as CFNumber)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_H264_Baseline_AutoLevel)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_MaxKeyFrameInterval, value: (targetFps * 2) as CFNumber)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, value: 2.0 as CFNumber)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: targetFps as CFNumber)
        let avgBitrate: Int = targetFps >= 50 ? 8_000_000 : 6_000_000
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AverageBitRate, value: avgBitrate as CFNumber)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ColorPrimaries, value: kCVImageBufferColorPrimaries_ITU_R_709_2)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_TransferFunction, value: kCVImageBufferTransferFunction_ITU_R_709_2)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_YCbCrMatrix, value: kCVImageBufferYCbCrMatrix_ITU_R_709_2)
        VTCompressionSessionPrepareToEncodeFrames(s)
        self.session = s
    }

    private func handleEncodedSample(_ sampleBuffer: CMSampleBuffer, width: UInt32, height: UInt32) {
        let ts = nowMs()
        let attachments = CMSampleBufferGetSampleAttachmentsArray(sampleBuffer, createIfNecessary: false) as? [[CFString: Any]]
        let isNotSync = (attachments?.first?[kCMSampleAttachmentKey_NotSync] as? Bool) ?? false
        let isKeyframe = !isNotSync

        let startCode = Data([0x00, 0x00, 0x00, 0x01])
        if isKeyframe, let fmt = CMSampleBufferGetFormatDescription(sampleBuffer) {
            var config = Data()
            var paramCount: Int = 0
            var nalHeaderLen: Int32 = 4
            if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                fmt,
                parameterSetIndex: 0,
                parameterSetPointerOut: nil,
                parameterSetSizeOut: nil,
                parameterSetCountOut: &paramCount,
                nalUnitHeaderLengthOut: &nalHeaderLen
            ) == noErr {
                for idx in 0..<paramCount {
                    var ptr: UnsafePointer<UInt8>?
                    var size: Int = 0
                    if CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmt,
                        parameterSetIndex: idx,
                        parameterSetPointerOut: &ptr,
                        parameterSetSizeOut: &size,
                        parameterSetCountOut: nil,
                        nalUnitHeaderLengthOut: nil
                    ) == noErr, let ptr = ptr, size > 0 {
                        config.append(startCode)
                        config.append(ptr, count: size)
                    }
                }
            }
            if !config.isEmpty {
                configLock.lock()
                let shouldEmitConfig = (config != lastConfig) || forceNextConfig
                if shouldEmitConfig {
                    lastConfig = config
                    forceNextConfig = false
                }
                configLock.unlock()
                if shouldEmitConfig {
                    writeFrame(kind: 1, width: width, height: height, timestampMs: ts, payload: config)
                }
            }
        }

        guard let blockBuffer = CMSampleBufferGetDataBuffer(sampleBuffer) else { return }
        var totalLength: Int = 0
        var dataPointer: UnsafeMutablePointer<Int8>?
        guard CMBlockBufferGetDataPointer(
            blockBuffer,
            atOffset: 0,
            lengthAtOffsetOut: nil,
            totalLengthOut: &totalLength,
            dataPointerOut: &dataPointer
        ) == noErr, let base = dataPointer else {
            return
        }

        var annexB = Data(capacity: totalLength + 32)
        var offset = 0
        while offset + 4 <= totalLength {
            var nalLenBE: UInt32 = 0
            memcpy(&nalLenBE, base.advanced(by: offset), 4)
            let nalLen = Int(UInt32(bigEndian: nalLenBE))
            offset += 4
            if nalLen <= 0 || offset + nalLen > totalLength {
                break
            }
            annexB.append(startCode)
            base.advanced(by: offset).withMemoryRebound(to: UInt8.self, capacity: nalLen) { u8Ptr in
                annexB.append(u8Ptr, count: nalLen)
            }
            offset += nalLen
        }

        if !annexB.isEmpty {
            writeFrame(kind: isKeyframe ? 2 : 3, width: width, height: height, timestampMs: ts, payload: annexB)
        }
    }

    deinit {
        if let s = session {
            VTCompressionSessionInvalidate(s)
        }
    }
}

private final class CaptureRunner: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate, @unchecked Sendable {
    private let oncePng: Bool
    private let minIntervalSec: Double
    private let ciContext = CIContext(options: nil)
    private let encoder: H264Encoder
    private let encodeQueue = DispatchQueue(label: "com.mgo.ioscapture.encode", qos: .userInteractive)
    private let stateLock = NSLock()
    private var lastFrameTime: Double = 0
    private var latestPixelBuffer: CVPixelBuffer?
    private var latestWidth: UInt32 = 0
    private var latestHeight: UInt32 = 0
    private var pendingSnap = false
    private var pendingKeyframe = false
    private var isEncoding = false
    private var pendingEncodeBuffer: CVPixelBuffer?
    private var pendingEncodeWidth: Int32 = 0
    private var pendingEncodeHeight: Int32 = 0
    private var pendingEncodeForceKey = false
    private var finishedOnce = false
    private var receivedAnyFrame = false
    private var keepaliveTimer: DispatchSourceTimer?
    private var startupWatchdogTimer: DispatchSourceTimer?

    init(oncePng: Bool, maxFps: Double, startupTimeoutSec: Double) {
        self.oncePng = oncePng
        // At >=60fps, CoreMediaIO USB delivery already runs at native 60Hz with ±1.5ms isochronous
        // jitter; gating on exact `1.0 / 60.0` drops ~45% of frames down to 30fps! Use 0.0 for
        // native 60fps and apply a 12% jitter margin for lower custom caps.
        self.minIntervalSec = (maxFps > 0 && maxFps < 60.0) ? ((1.0 / maxFps) * 0.88) : 0.0
        self.encoder = H264Encoder(targetFps: maxFps)
        super.init()
        if !oncePng {
            startStaticScreenKeepalive()
            startFirstFrameWatchdog(timeoutSec: startupTimeoutSec)
        }
    }

    private func startFirstFrameWatchdog(timeoutSec: Double) {
        guard timeoutSec > 0 else { return }
        let timer = DispatchSource.makeTimerSource(queue: encodeQueue)
        timer.schedule(deadline: .now() + timeoutSec)
        timer.setEventHandler { [weak self] in
            guard let self = self else { return }
            self.stateLock.lock()
            let gotFrame = self.receivedAnyFrame
            self.stateLock.unlock()
            if !gotFrame {
                let auth = cameraAuthStatusLabel()
                let running = shutdownQueue.sync { activeCaptureSession?.isRunning ?? false }
                let msg = String(
                    format: "mgo-ios-capture: no video frames received within %.1fs after session.startRunning() (is_running=%@, camera_auth=%@; iPhone screen may be locked/off or CoreMediaIO blocked by iPhone Mirroring/QuickTime)\n",
                    timeoutSec,
                    running ? "true" : "false",
                    auth
                )
                fputs(msg, stderr)
                cleanShutdown(code: 6)
            }
        }
        timer.resume()
        startupWatchdogTimer = timer
    }

    private func startStaticScreenKeepalive() {
        // Low-cadence 10s static keepalive keeps static iPhone screens near ~0% CPU while
        // explicit `KEYFRAME\n` commands still deliver immediate IDR frames for new viewers.
        let keepaliveSec: Double = 10.0
        let timer = DispatchSource.makeTimerSource(queue: encodeQueue)
        timer.schedule(deadline: .now() + keepaliveSec, repeating: keepaliveSec)
        timer.setEventHandler { [weak self] in
            guard let self = self else { return }
            let now = CFAbsoluteTimeGetCurrent()
            self.stateLock.lock()
            let elapsed = now - self.lastFrameTime
            let pb = self.latestPixelBuffer
            let w = self.latestWidth
            let h = self.latestHeight
            if pb != nil && elapsed >= (keepaliveSec - 0.5) {
                self.lastFrameTime = now
            }
            self.stateLock.unlock()

            if let pb = pb, elapsed >= (keepaliveSec - 0.5), w > 0, h > 0 {
                self.encoder.encode(
                    pixelBuffer: pb,
                    width: Int32(w),
                    height: Int32(h),
                    forceKeyframe: true,
                    forceEmitConfig: false
                )
            }
        }
        timer.resume()
        keepaliveTimer = timer
    }

    func requestKeyframe() {
        stateLock.lock()
        pendingKeyframe = true
        let fallbackPb = latestPixelBuffer
        let fallbackW = latestWidth
        let fallbackH = latestHeight
        stateLock.unlock()

        if let fallbackPb = fallbackPb, fallbackW > 0, fallbackH > 0 {
            encodeQueue.asyncAfter(deadline: .now() + 0.10) { [weak self] in
                guard let self = self else { return }
                self.stateLock.lock()
                let stillPending = self.pendingKeyframe
                if stillPending {
                    self.pendingKeyframe = false
                    self.lastFrameTime = CFAbsoluteTimeGetCurrent()
                }
                self.stateLock.unlock()
                if stillPending {
                    self.encoder.encode(
                        pixelBuffer: fallbackPb,
                        width: Int32(fallbackW),
                        height: Int32(fallbackH),
                        forceKeyframe: true,
                        forceEmitConfig: true
                    )
                }
            }
        }
    }

    func requestSnapshot() {
        stateLock.lock()
        pendingSnap = true
        let fallbackPb = latestPixelBuffer
        let fallbackW = latestWidth
        let fallbackH = latestHeight
        stateLock.unlock()

        // Prefer the next freshly captured USB frame (typically <=17ms at 60fps).
        // Fall back to the latest buffered frame only if no new frame arrives within 180ms.
        if let fallbackPb = fallbackPb {
            DispatchQueue.global(qos: .userInteractive).asyncAfter(deadline: .now() + 0.18) { [weak self] in
                guard let self = self else { return }
                self.stateLock.lock()
                let stillPending = self.pendingSnap
                if stillPending {
                    self.pendingSnap = false
                }
                self.stateLock.unlock()
                if stillPending {
                    self.emitPng(pixelBuffer: fallbackPb, width: fallbackW, height: fallbackH)
                }
            }
        }
    }

    private func emitPng(pixelBuffer: CVPixelBuffer, width: UInt32, height: UInt32) {
        guard let png = encodePixelBufferToPng(pixelBuffer, ciContext: ciContext) else { return }
        writeFrame(kind: 4, width: width, height: height, timestampMs: nowMs(), payload: png)
    }

    func captureOutput(
        _ output: AVCaptureOutput,
        didOutput sampleBuffer: CMSampleBuffer,
        from connection: AVCaptureConnection
    ) {
        guard let pixelBuffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return }
        let w = UInt32(CVPixelBufferGetWidth(pixelBuffer))
        let h = UInt32(CVPixelBufferGetHeight(pixelBuffer))
        if w == 0 || h == 0 { return }

        if oncePng {
            stateLock.lock()
            if finishedOnce {
                stateLock.unlock()
                return
            }
            finishedOnce = true
            stateLock.unlock()
            emitPng(pixelBuffer: pixelBuffer, width: w, height: h)
            cleanShutdown(code: 0)
        }

        let now = CFAbsoluteTimeGetCurrent()
        stateLock.lock()
        let firstFrame = !receivedAnyFrame
        receivedAnyFrame = true
        latestPixelBuffer = pixelBuffer
        latestWidth = w
        latestHeight = h
        let shouldSnap = pendingSnap
        if shouldSnap {
            pendingSnap = false
        }
        let shouldForceKey = pendingKeyframe
        if shouldForceKey {
            pendingKeyframe = false
        }
        let allowEncode = shouldForceKey || (now - lastFrameTime) >= minIntervalSec
        if allowEncode {
            lastFrameTime = now
        }
        stateLock.unlock()

        if firstFrame {
            startupWatchdogTimer?.cancel()
            startupWatchdogTimer = nil
        }

        if shouldSnap {
            emitPng(pixelBuffer: pixelBuffer, width: w, height: h)
        }
        if allowEncode {
            enqueueLatestFrameForEncode(
                pixelBuffer: pixelBuffer,
                width: Int32(w),
                height: Int32(h),
                forceKey: shouldForceKey
            )
        }
    }

    /// Single-slot coalescing dispatch to `encodeQueue`: guarantees strictly zero encoder backlog
    /// and never starves CoreMediaIO's CVPixelBuffer pool if VideoToolbox briefly exceeds 16.6ms.
    private func enqueueLatestFrameForEncode(
        pixelBuffer: CVPixelBuffer,
        width: Int32,
        height: Int32,
        forceKey: Bool
    ) {
        stateLock.lock()
        pendingEncodeBuffer = pixelBuffer
        pendingEncodeWidth = width
        pendingEncodeHeight = height
        if forceKey {
            pendingEncodeForceKey = true
        }
        if isEncoding {
            stateLock.unlock()
            return
        }
        isEncoding = true
        stateLock.unlock()

        encodeQueue.async { [weak self] in
            guard let self = self else { return }
            while true {
                self.stateLock.lock()
                guard let pb = self.pendingEncodeBuffer else {
                    self.isEncoding = false
                    self.stateLock.unlock()
                    return
                }
                let ew = self.pendingEncodeWidth
                let eh = self.pendingEncodeHeight
                let eKey = self.pendingEncodeForceKey
                self.pendingEncodeBuffer = nil
                self.pendingEncodeForceKey = false
                self.stateLock.unlock()

                self.encoder.encode(
                    pixelBuffer: pb,
                    width: ew,
                    height: eh,
                    forceKeyframe: eKey,
                    forceEmitConfig: eKey
                )
            }
        }
    }
}

// Ignore SIGPIPE so a closed stdout pipe never terminates mid-teardown; handle SIGTERM/SIGINT cleanly.
signal(SIGPIPE, SIG_IGN)
signal(SIGTERM, SIG_IGN)
signal(SIGINT, SIG_IGN)
private let sigTermSource = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .global(qos: .userInitiated))
sigTermSource.setEventHandler { cleanShutdown(code: 0) }
sigTermSource.resume()
private let sigIntSource = DispatchSource.makeSignalSource(signal: SIGINT, queue: .global(qos: .userInitiated))
sigIntSource.setEventHandler { cleanShutdown(code: 0) }
sigIntSource.resume()

private func isAudioDisabledByEnv() -> Bool {
    guard let raw = ProcessInfo.processInfo.environment["MGO_IOS_AUDIO"] else {
        return false
    }
    let normalized = raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
    return normalized == "0" || normalized == "false" || normalized == "no" || normalized == "off"
}

// Parse CLI args: --udid <UDID> [--max-fps 60] [--once-png] [--no-audio] [--device-timeout 4.5] [--startup-timeout 5.0]
var udid: String? = nil
var maxFps: Double = 60.0
var oncePng = false
var noAudio = false
var deviceTimeoutSec: Double? = nil
var startupTimeoutSec: Double? = nil
var args = Array(CommandLine.arguments.dropFirst())
var i = 0
while i < args.count {
    switch args[i] {
    case "--udid":
        if i + 1 < args.count { udid = args[i + 1]; i += 2 } else { i += 1 }
    case "--max-fps":
        if i + 1 < args.count, let v = Double(args[i + 1]) { maxFps = max(1.0, min(60.0, v)); i += 2 } else { i += 1 }
    case "--device-timeout":
        if i + 1 < args.count, let v = Double(args[i + 1]) { deviceTimeoutSec = max(0.5, min(30.0, v)); i += 2 } else { i += 1 }
    case "--startup-timeout":
        if i + 1 < args.count, let v = Double(args[i + 1]) { startupTimeoutSec = max(1.0, min(30.0, v)); i += 2 } else { i += 1 }
    case "--once-png":
        oncePng = true; i += 1
    case "--no-audio":
        noAudio = true; i += 1
    default:
        i += 1
    }
}

guard let targetUdid = udid, !targetUdid.isEmpty else {
    fputs("usage: mgo-ios-capture --udid <UDID> [--max-fps 60] [--once-png] [--no-audio] [--device-timeout 4.5] [--startup-timeout 5.0]\n", stderr)
    exit(2)
}

let resolvedDeviceTimeout = deviceTimeoutSec ?? (oncePng ? 6.0 : 4.5)
let resolvedStartupTimeout = startupTimeoutSec ?? (oncePng ? 8.0 : 5.0)

let cmioStatus = enableIosScreenCaptureDevices()
if cmioStatus != noErr {
    fputs("mgo-ios-capture: CMIOObjectSetPropertyData(AllowScreenCaptureDevices=1) returned status \(cmioStatus)\n", stderr)
}
let (maybeDevice, discoveryDiag) = waitForDevice(
    udid: targetUdid,
    timeoutSec: resolvedDeviceTimeout,
    cmioStatus: cmioStatus
)
guard let device = maybeDevice else {
    fputs("\(discoveryDiag)\n", stderr)
    exit(3)
}

let session = AVCaptureSession()
do {
    let input = try AVCaptureDeviceInput(device: device)
    guard session.canAddInput(input) else {
        fputs("mgo-ios-capture: cannot add AVCaptureDeviceInput\n", stderr)
        exit(4)
    }
    session.addInput(input)
} catch {
    fputs("mgo-ios-capture: input init error: \(error)\n", stderr)
    exit(4)
}

let output = AVCaptureVideoDataOutput()
output.alwaysDiscardsLateVideoFrames = true
private let runner = CaptureRunner(oncePng: oncePng, maxFps: maxFps, startupTimeoutSec: resolvedStartupTimeout)
let captureQueue = DispatchQueue(label: "com.mgo.ioscapture.video", qos: .userInteractive)
output.setSampleBufferDelegate(runner, queue: captureQueue)
guard session.canAddOutput(output) else {
    fputs("mgo-ios-capture: cannot add AVCaptureVideoDataOutput\n", stderr)
    exit(5)
}
session.addOutput(output)

// Prefer highest native capture frame rate up to `maxFps` (typically 60fps) when CoreMediaIO
// exposes configurable frame rate ranges, so iPhone screen capture never caps at 15-30fps.
if !oncePng {
    let ranges = device.activeFormat.videoSupportedFrameRateRanges
    if let bestRange = ranges.max(by: { $0.maxFrameRate < $1.maxFrameRate }),
       bestRange.maxFrameRate >= 30.0
    {
        let minDur = bestRange.minFrameDuration
        let maxDur = bestRange.maxFrameDuration
        let desiredFps = min(maxFps, bestRange.maxFrameRate)
        if desiredFps >= bestRange.minFrameRate,
           desiredFps > 0,
           minDur.isValid && minDur.isNumeric,
           maxDur.isValid && maxDur.isNumeric,
           CMTimeCompare(minDur, maxDur) <= 0
        {
            // Use `bestRange.minFrameDuration` directly when targeting max frame rate so
            // fractional hardware rates like 59.94fps (`1001/60000`) never round below
            // `minFrameDuration` and trigger an uncaught Obj-C `NSInvalidArgumentException`.
            let targetDuration: CMTime
            if desiredFps + 0.001 >= bestRange.maxFrameRate {
                targetDuration = minDur
            } else {
                let computed = CMTimeMakeWithSeconds(1.0 / desiredFps, preferredTimescale: 60000)
                if computed.isValid && computed.isNumeric {
                    targetDuration = CMTimeMinimum(CMTimeMaximum(computed, minDur), maxDur)
                } else {
                    targetDuration = minDur
                }
            }
            do {
                try device.lockForConfiguration()
                defer { device.unlockForConfiguration() }
                let currentMax = device.activeVideoMaxFrameDuration
                if currentMax.isValid && currentMax.isNumeric && CMTimeCompare(targetDuration, currentMax) > 0 {
                    device.activeVideoMaxFrameDuration = targetDuration
                    device.activeVideoMinFrameDuration = targetDuration
                } else {
                    device.activeVideoMinFrameDuration = targetDuration
                    device.activeVideoMaxFrameDuration = targetDuration
                }
            } catch {
                // Muxed CoreMediaIO iOS screen devices may manage cadence automatically; continue cleanly.
            }
        }
    }
}

// Forward iPhone USB muxed CoreMediaIO audio to Mac default speakers during live streaming
// so iOS "系统捕捉" audio routing is audible instead of silently dropped.
// Always disabled for `--once-png` snapshots, `--no-audio`, or `MGO_IOS_AUDIO=0|false`.
private var audioPreviewOutput: AVCaptureAudioPreviewOutput? = nil
let enableAudioPassthrough = !oncePng && !noAudio && !isAudioDisabledByEnv()
if enableAudioPassthrough {
    let audioPreview = AVCaptureAudioPreviewOutput()
    audioPreview.outputDeviceUniqueID = nil
    audioPreview.volume = 1.0
    if session.canAddOutput(audioPreview) {
        session.addOutput(audioPreview)
        audioPreviewOutput = audioPreview
    } else {
        fputs("mgo-ios-capture: warning: AVCaptureAudioPreviewOutput unavailable; continuing video-only\n", stderr)
    }
}

private let runtimeErrorObserver = NotificationCenter.default.addObserver(
    forName: AVCaptureSession.runtimeErrorNotification,
    object: session,
    queue: nil
) { note in
    let desc = (note.userInfo?[AVCaptureSessionErrorKey] as? NSError)?.localizedDescription ?? "unknown"
    fputs("mgo-ios-capture: AVCaptureSession runtime error: \(desc)\n", stderr)
    cleanShutdown(code: 7)
}

private let interruptedObserver = NotificationCenter.default.addObserver(
    forName: AVCaptureSession.wasInterruptedNotification,
    object: session,
    queue: nil
) { _ in
    fputs("mgo-ios-capture: AVCaptureSession interrupted\n", stderr)
}

setActiveCaptureSession(session, audioPreview: audioPreviewOutput)

if !oncePng {
    DispatchQueue.global(qos: .utility).async {
        while let line = readLine() {
            let cmd = line.trimmingCharacters(in: .whitespacesAndNewlines)
            if cmd == "SNAP" {
                runner.requestSnapshot()
            } else if cmd == "KEYFRAME" {
                runner.requestKeyframe()
            } else if cmd == "QUIT" {
                cleanShutdown(code: 0)
            }
        }
        // Stdin EOF -> parent exited.
        cleanShutdown(code: 0)
    }
}

session.startRunning()
if !session.isRunning {
    fputs("mgo-ios-capture: AVCaptureSession failed to enter running state (camera_auth=\(cameraAuthStatusLabel()))\n", stderr)
    cleanShutdown(code: 7)
}
if oncePng {
    RunLoop.main.run(until: Date(timeIntervalSinceNow: resolvedStartupTimeout))
    fputs("mgo-ios-capture: timeout waiting for first frame (once-png)\n", stderr)
    cleanShutdown(code: 6)
} else {
    RunLoop.main.run()
}
