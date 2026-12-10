// SPDX-License-Identifier: Apache-2.0
//
// Hardware-accelerated H.264 VideoToolbox display surface using AVSampleBufferDisplayLayer
// (zero software decode overhead) with lightweight UIImage fallback for PNG frames and
// 0ms touch-to-pointer human preemption.

import SwiftUI
import UIKit
import AVFoundation
import CoreMedia

final class HardwareMirrorUIView: UIView {
    private let displayLayer = AVSampleBufferDisplayLayer()
    private let pngImageView = UIImageView()

    private var sps: Data?
    private var pps: Data?
    private var formatDesc: CMVideoFormatDescription?

    var targetWidth: Int = 360
    var targetHeight: Int = 640
    var onPointerEvent: ((String, Int, Int) -> Void)?

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .black
        isMultipleTouchEnabled = false

        displayLayer.videoGravity = .resizeAspect
        layer.addSublayer(displayLayer)

        pngImageView.contentMode = .scaleAspectFit
        pngImageView.backgroundColor = .clear
        pngImageView.isHidden = true
        addSubview(pngImageView)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        displayLayer.frame = bounds
        CATransaction.commit()
        pngImageView.frame = bounds
    }

    func enqueueFrame(_ frame: MirrorFramePayload) {
        switch frame {
        case .h264Config(let data, _):
            parseParameterSets(fromAnnexB: data)
        case .h264Keyframe(let data, let tsMs):
            parseParameterSets(fromAnnexB: data)
            enqueueAnnexBVideo(data, timestampMs: tsMs, isKeyframe: true)
        case .h264Delta(let data, let tsMs):
            enqueueAnnexBVideo(data, timestampMs: tsMs, isKeyframe: false)
        case .png(let data, _):
            if let img = UIImage(data: data) {
                DispatchQueue.main.async {
                    self.pngImageView.isHidden = false
                    self.pngImageView.image = img
                }
            }
        }
    }

    // MARK: - Touch-to-Pointer 0ms Human Preemption

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        if let pt = mapTouchToTarget(touches.first) {
            onPointerEvent?("pointer_down", pt.x, pt.y)
        }
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        if let pt = mapTouchToTarget(touches.first) {
            onPointerEvent?("pointer_move", pt.x, pt.y)
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        if let pt = mapTouchToTarget(touches.first) {
            onPointerEvent?("pointer_up", pt.x, pt.y)
        }
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        if let pt = mapTouchToTarget(touches.first) {
            onPointerEvent?("pointer_up", pt.x, pt.y)
        }
    }

    private func mapTouchToTarget(_ touch: UITouch?) -> (x: Int, y: Int)? {
        guard let touch, bounds.width > 0, bounds.height > 0, targetWidth > 0, targetHeight > 0 else {
            return nil
        }
        let loc = touch.location(in: self)
        let targetAspect = CGFloat(targetWidth) / CGFloat(targetHeight)
        let viewAspect = bounds.width / bounds.height

        let fitted: CGRect
        if viewAspect > targetAspect {
            let h = bounds.height
            let w = h * targetAspect
            fitted = CGRect(x: (bounds.width - w) * 0.5, y: 0, width: w, height: h)
        } else {
            let w = bounds.width
            let h = w / targetAspect
            fitted = CGRect(x: 0, y: (bounds.height - h) * 0.5, width: w, height: h)
        }

        let nx = min(max((loc.x - fitted.minX) / fitted.width, 0), 1)
        let ny = min(max((loc.y - fitted.minY) / fitted.height, 0), 1)
        return (Int(nx * CGFloat(targetWidth)), Int(ny * CGFloat(targetHeight)))
    }

    // MARK: - Annex-B -> AVCC VideoToolbox SampleBuffer Pipeline

    private func splitAnnexBNals(_ data: Data) -> [Data] {
        var nals: [Data] = []
        let bytes = [UInt8](data)
        let count = bytes.count
        var i = 0
        var nalStart: Int? = nil

        while i + 2 < count {
            let isFour = (i + 3 < count && bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 0 && bytes[i + 3] == 1)
            let isThree = (bytes[i] == 0 && bytes[i + 1] == 0 && bytes[i + 2] == 1)
            if isFour || isThree {
                if let start = nalStart, i > start {
                    nals.append(Data(bytes[start..<i]))
                }
                i += isFour ? 4 : 3
                nalStart = i
            } else {
                i += 1
            }
        }
        if let start = nalStart, start < count {
            nals.append(Data(bytes[start..<count]))
        }
        return nals
    }

    private func parseParameterSets(fromAnnexB data: Data) {
        var changed = false
        for nal in splitAnnexBNals(data) {
            guard let first = nal.first else { continue }
            let nalType = first & 0x1F
            if nalType == 7 {
                sps = nal
                changed = true
            } else if nalType == 8 {
                pps = nal
                changed = true
            }
        }
        guard changed, let sps, let pps else { return }

        var newDesc: CMVideoFormatDescription?
        let status: OSStatus = sps.withUnsafeBytes { spsBuf in
            pps.withUnsafeBytes { ppsBuf in
                guard let spsPtr = spsBuf.bindMemory(to: UInt8.self).baseAddress,
                      let ppsPtr = ppsBuf.bindMemory(to: UInt8.self).baseAddress
                else { return -1 }
                let pointers: [UnsafePointer<UInt8>] = [spsPtr, ppsPtr]
                let sizes: [Int] = [sps.count, pps.count]
                return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    allocator: kCFAllocatorDefault,
                    parameterSetCount: 2,
                    parameterSetPointers: pointers,
                    parameterSetSizes: sizes,
                    nalUnitHeaderLength: 4,
                    formatDescriptionOut: &newDesc
                )
            }
        }
        if status == noErr, let desc = newDesc {
            formatDesc = desc
        }
    }

    private func enqueueAnnexBVideo(_ data: Data, timestampMs: UInt64, isKeyframe: Bool) {
        guard let desc = formatDesc else { return }
        var avcc = Data()
        for nal in splitAnnexBNals(data) {
            guard let first = nal.first else { continue }
            let nalType = first & 0x1F
            if nalType == 7 || nalType == 8 { continue }
            var lengthBE = UInt32(nal.count).bigEndian
            withUnsafeBytes(of: &lengthBE) { avcc.append(contentsOf: $0) }
            avcc.append(nal)
        }
        guard !avcc.isEmpty else { return }

        var blockBuffer: CMBlockBuffer?
        let allocStatus = CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault,
            memoryBlock: nil,
            blockLength: avcc.count,
            blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil,
            offsetToData: 0,
            dataLength: avcc.count,
            flags: 0,
            blockBufferOut: &blockBuffer
        )
        guard allocStatus == kCMBlockBufferNoErr, let block = blockBuffer else { return }

        let copyStatus = avcc.withUnsafeBytes { rawBuf -> OSStatus in
            guard let ptr = rawBuf.baseAddress else { return -1 }
            return CMBlockBufferReplaceDataBytes(
                with: ptr,
                blockBuffer: block,
                offsetIntoDestination: 0,
                dataLength: avcc.count
            )
        }
        guard copyStatus == kCMBlockBufferNoErr else { return }

        var timing = CMSampleTimingInfo(
            duration: CMTime.invalid,
            presentationTimeStamp: CMTime(value: Int64(timestampMs), timescale: 1000),
            decodeTimeStamp: CMTime.invalid
        )
        var sampleSize = avcc.count
        var sampleBuffer: CMSampleBuffer?
        let sbStatus = CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault,
            dataBuffer: block,
            formatDescription: desc,
            sampleCount: 1,
            sampleTimingEntryCount: 1,
            sampleTimingArray: &timing,
            sampleSizeEntryCount: 1,
            sampleSizeArray: &sampleSize,
            sampleBufferOut: &sampleBuffer
        )
        guard sbStatus == noErr, let sample = sampleBuffer else { return }

        if let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true) {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(attachments, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(
                dict,
                Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
            )
            if !isKeyframe {
                CFDictionarySetValue(
                    dict,
                    Unmanaged.passUnretained(kCMSampleAttachmentKey_NotSync).toOpaque(),
                    Unmanaged.passUnretained(kCFBooleanTrue).toOpaque()
                )
            }
        }

        DispatchQueue.main.async {
            self.pngImageView.isHidden = true
            if self.displayLayer.status == .failed {
                self.displayLayer.flush()
            }
            self.displayLayer.enqueue(sample)
        }
    }
}

struct MirrorDisplayView: UIViewRepresentable {
    let stream: MirrorStreamClient
    let targetWidth: Int
    let targetHeight: Int

    func makeUIView(context: Context) -> HardwareMirrorUIView {
        let view = HardwareMirrorUIView()
        view.targetWidth = targetWidth
        view.targetHeight = targetHeight
        view.onPointerEvent = { type, x, y in
            stream.sendHumanPointer(type: type, x: x, y: y)
        }
        stream.onFrame = { [weak view] frame in
            view?.enqueueFrame(frame)
        }
        return view
    }

    func updateUIView(_ uiView: HardwareMirrorUIView, context: Context) {
        uiView.targetWidth = targetWidth
        uiView.targetHeight = targetHeight
    }
}
