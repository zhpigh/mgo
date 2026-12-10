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

private func writeFrame(kind: UInt8, width: UInt32, height: UInt32, timestampMs: UInt64, payload: Data) {
    var header = Data(capacity: 21)
    header.append(kind)
    var wBE = width.bigEndian
    var hBE = height.bigEndian
    var tsBE = timestampMs.bigEndian
    var lenBE = UInt32(payload.count).bigEndian
    withUnsafeBytes(of: &wBE) { header.append(contentsOf: $0) }
    withUnsafeBytes(of: &hBE) { header.append(contentsOf: $0) }
    withUnsafeBytes(of: &tsBE) { header.append(contentsOf: $0) }
    withUnsafeBytes(of: &lenBE) { header.append(contentsOf: $0) }

    stdoutLock.lock()
    defer { stdoutLock.unlock() }
    do {
        try stdoutHandle.write(contentsOf: header)
        try stdoutHandle.write(contentsOf: payload)
    } catch {
        // Parent closed stdout pipe; exit cleanly.
        exit(0)
    }
}

private func nowMs() -> UInt64 {
    UInt64(Date().timeIntervalSince1970 * 1000.0)
}

private func enableIosScreenCaptureDevices() {
    var prop = CMIOObjectPropertyAddress(
        mSelector: CMIOObjectPropertySelector(kCMIOHardwarePropertyAllowScreenCaptureDevices),
        mScope: CMIOObjectPropertyScope(kCMIOObjectPropertyScopeGlobal),
        mElement: CMIOObjectPropertyElement(kCMIOObjectPropertyElementMain)
    )
    var allow: UInt32 = 1
    _ = CMIOObjectSetPropertyData(
        CMIOObjectID(kCMIOObjectSystemObject),
        &prop,
        0,
        nil,
        UInt32(MemoryLayout<UInt32>.size),
        &allow
    )
}

private func waitForDevice(udid: String, timeoutSec: Double) -> AVCaptureDevice? {
    let deadline = Date(timeIntervalSinceNow: timeoutSec)
    while Date() < deadline {
        if let dev = AVCaptureDevice(uniqueID: udid) {
            return dev
        }
        RunLoop.main.run(mode: .default, before: Date(timeIntervalSinceNow: 0.1))
    }
    return AVCaptureDevice(uniqueID: udid)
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
    private var session: VTCompressionSession?
    private var configuredWidth: Int32 = 0
    private var configuredHeight: Int32 = 0
    private var lastConfig: Data?
    private var frameIndex: Int64 = 0

    func encode(pixelBuffer: CVPixelBuffer, pts: CMTime, width: Int32, height: Int32) {
        if session == nil || configuredWidth != width || configuredHeight != height {
            resetSession(width: width, height: height)
        }
        guard let session = session else { return }

        var flags = VTEncodeInfoFlags()
        var frameProps: CFDictionary? = nil
        if frameIndex % 30 == 0 {
            let dict: [CFString: Any] = [kVTEncodeFrameOptionKey_ForceKeyFrame: true]
            frameProps = dict as CFDictionary
        }
        frameIndex += 1

        let w = UInt32(width)
        let h = UInt32(height)
        let status = VTCompressionSessionEncodeFrame(
            session,
            imageBuffer: pixelBuffer,
            presentationTimeStamp: pts,
            duration: .invalid,
            frameProperties: frameProps,
            infoFlagsOut: &flags
        ) { [weak self] status, _, sampleBuffer in
            guard status == noErr, let sampleBuffer = sampleBuffer, let self = self else { return }
            self.handleEncodedSample(sampleBuffer, width: w, height: h)
        }
        if status != noErr {
            fputs("mgo-ios-capture: VTCompressionSessionEncodeFrame error \(status)\n", stderr)
        }
    }

    private func resetSession(width: Int32, height: Int32) {
        if let old = session {
            VTCompressionSessionInvalidate(old)
        }
        session = nil
        configuredWidth = width
        configuredHeight = height
        lastConfig = nil
        frameIndex = 0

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
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ProfileLevel, value: kVTProfileLevel_H264_Baseline_AutoLevel)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_MaxKeyFrameInterval, value: 30 as CFNumber)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: 30 as CFNumber)
        VTSessionSetProperty(s, key: kVTCompressionPropertyKey_AverageBitRate, value: 4_000_000 as CFNumber)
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
            if !config.isEmpty && config != lastConfig {
                lastConfig = config
                writeFrame(kind: 1, width: width, height: height, timestampMs: ts, payload: config)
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
    private let encoder = H264Encoder()
    private let stateLock = NSLock()
    private var lastFrameTime: Double = 0
    private var latestPixelBuffer: CVPixelBuffer?
    private var latestWidth: UInt32 = 0
    private var latestHeight: UInt32 = 0
    private var pendingSnap = false
    private var finishedOnce = false

    init(oncePng: Bool, maxFps: Double) {
        self.oncePng = oncePng
        self.minIntervalSec = maxFps > 0 ? (1.0 / maxFps) : 0.0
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
            exit(0)
        }

        let now = CFAbsoluteTimeGetCurrent()
        stateLock.lock()
        latestPixelBuffer = pixelBuffer
        latestWidth = w
        latestHeight = h
        let shouldSnap = pendingSnap
        if shouldSnap {
            pendingSnap = false
        }
        let allowEncode = (now - lastFrameTime) >= minIntervalSec
        if allowEncode {
            lastFrameTime = now
        }
        stateLock.unlock()

        if shouldSnap {
            emitPng(pixelBuffer: pixelBuffer, width: w, height: h)
        }
        if allowEncode {
            let pts = CMSampleBufferGetPresentationTimeStamp(sampleBuffer)
            encoder.encode(pixelBuffer: pixelBuffer, pts: pts, width: Int32(w), height: Int32(h))
        }
    }
}

// Parse CLI args: --udid <UDID> [--max-fps 30] [--once-png]
var udid: String? = nil
var maxFps: Double = 30.0
var oncePng = false
var args = Array(CommandLine.arguments.dropFirst())
var i = 0
while i < args.count {
    switch args[i] {
    case "--udid":
        if i + 1 < args.count { udid = args[i + 1]; i += 2 } else { i += 1 }
    case "--max-fps":
        if i + 1 < args.count, let v = Double(args[i + 1]) { maxFps = max(1.0, min(60.0, v)); i += 2 } else { i += 1 }
    case "--once-png":
        oncePng = true; i += 1
    default:
        i += 1
    }
}

guard let targetUdid = udid, !targetUdid.isEmpty else {
    fputs("usage: mgo-ios-capture --udid <UDID> [--max-fps 30] [--once-png]\n", stderr)
    exit(2)
}

enableIosScreenCaptureDevices()
guard let device = waitForDevice(udid: targetUdid, timeoutSec: 4.0) else {
    fputs("mgo-ios-capture: iOS screen capture device not found for udid \(targetUdid)\n", stderr)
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
private let runner = CaptureRunner(oncePng: oncePng, maxFps: maxFps)
let captureQueue = DispatchQueue(label: "com.mgo.ioscapture.video")
output.setSampleBufferDelegate(runner, queue: captureQueue)
guard session.canAddOutput(output) else {
    fputs("mgo-ios-capture: cannot add AVCaptureVideoDataOutput\n", stderr)
    exit(5)
}
session.addOutput(output)

if !oncePng {
    DispatchQueue.global(qos: .utility).async {
        while let line = readLine() {
            let cmd = line.trimmingCharacters(in: .whitespacesAndNewlines)
            if cmd == "SNAP" {
                runner.requestSnapshot()
            } else if cmd == "QUIT" {
                exit(0)
            }
        }
        // Stdin EOF -> parent exited.
        exit(0)
    }
}

session.startRunning()
if oncePng {
    RunLoop.main.run(until: Date(timeIntervalSinceNow: 8.0))
    fputs("mgo-ios-capture: timeout waiting for first frame\n", stderr)
    exit(6)
} else {
    RunLoop.main.run()
}
