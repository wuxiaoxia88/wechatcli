// Usage: swift make_ocr_fixture.swift > m11.wxgf
// With --mask, emit synthetic ink runs (x y length) instead of the encoded fixture.
import CoreGraphics
import CoreMedia
import CoreText
import CoreVideo
import Foundation
import VideoToolbox

let width = 960
let height = 160
var buffer: CVPixelBuffer?
precondition(CVPixelBufferCreate(nil, width, height, kCVPixelFormatType_32BGRA,
    nil, &buffer) == noErr)
let frame = buffer!
CVPixelBufferLockBaseAddress(frame, [])
let stride = CVPixelBufferGetBytesPerRow(frame)
let pixels = CVPixelBufferGetBaseAddress(frame)!
let colors = CGColorSpaceCreateDeviceRGB()
let ctx = CGContext(data: pixels, width: width, height: height, bitsPerComponent: 8,
    bytesPerRow: stride, space: colors,
    bitmapInfo: CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.noneSkipFirst.rawValue)!
ctx.setFillColor(gray: 1, alpha: 1)
ctx.fill(CGRect(x: 0, y: 0, width: width, height: height))
let attributes: [NSAttributedString.Key: Any] = [
    NSAttributedString.Key(kCTFontAttributeName as String): CTFontCreateWithName("PingFangSC-Regular" as CFString, 54, nil),
    NSAttributedString.Key(kCTForegroundColorAttributeName as String): CGColor(gray: 0, alpha: 1),
]
let line = CTLineCreateWithAttributedString(NSAttributedString(
    string: "快递单号 1234567890 ABC", attributes: attributes))
ctx.textPosition = CGPoint(x: 48, y: 57)
CTLineDraw(line, ctx)
if CommandLine.arguments.contains("--mask") {
    let rgb = pixels.assumingMemoryBound(to: UInt8.self)
    for y in 0..<height {
        var x = 0
        while x < width {
            let start = x
            while x < width && rgb[y * stride + x * 4] < 128 { x += 1 }
            if x > start {
                print("\(start) \(y) \(x - start)")
            } else {
                x += 1
            }
        }
    }
    CVPixelBufferUnlockBaseAddress(frame, [])
    exit(0)
}
CVPixelBufferUnlockBaseAddress(frame, [])

final class Encoded: @unchecked Sendable { var data = Data() }
let encoded = Encoded()
let callback: VTCompressionOutputCallback = { context, _, status, _, sample in
    guard status == noErr, let sample, let context,
          let format = CMSampleBufferGetFormatDescription(sample),
          let block = CMSampleBufferGetDataBuffer(sample) else { return }

    var stream = Data()
    for index in 0..<3 {
        var ptr: UnsafePointer<UInt8>?
        var count = 0
        guard CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(format,
            parameterSetIndex: index, parameterSetPointerOut: &ptr,
            parameterSetSizeOut: &count, parameterSetCountOut: nil,
            nalUnitHeaderLengthOut: nil) == noErr, let ptr else { return }
        stream.append(contentsOf: [0, 0, 0, 1])
        stream.append(ptr, count: count)
    }
    var payload = Data(count: CMBlockBufferGetDataLength(block))
    let copied = payload.withUnsafeMutableBytes {
        CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: $0.count, destination: $0.baseAddress!)
    }
    guard copied == noErr else { return }
    var offset = 0
    while offset + 4 <= payload.count {
        let count = payload[offset..<offset + 4].reduce(0) { $0 * 256 + Int($1) }
        offset += 4
        guard count > 0, offset + count <= payload.count else { return }
        stream.append(contentsOf: [0, 0, 0, 1])
        stream.append(payload[offset..<offset + count])
        offset += count
    }

    // Header, then a big-endian partition length and its Annex-B payload.
    var wrapped = Data([0x77, 0x78, 0x67, 0x66, 0x12, 0, 0, 0, 0x03, 0xc0, 0, 0xa0, 0, 0, 0, 0, 0, 0])
    var size = UInt32(stream.count).bigEndian
    withUnsafeBytes(of: &size) { wrapped.append(contentsOf: $0) }
    wrapped.append(stream)
    Unmanaged<Encoded>.fromOpaque(context).takeUnretainedValue().data = wrapped
}
var session: VTCompressionSession?
precondition(VTCompressionSessionCreate(allocator: nil, width: Int32(width), height: Int32(height),
    codecType: kCMVideoCodecType_HEVC, encoderSpecification: nil, imageBufferAttributes: nil,
    compressedDataAllocator: nil, outputCallback: callback,
    refcon: Unmanaged.passUnretained(encoded).toOpaque(), compressionSessionOut: &session) == noErr)
let encoder = session!
precondition(VTSessionSetProperty(encoder, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse) == noErr)
precondition(VTCompressionSessionEncodeFrame(encoder, imageBuffer: frame,
    presentationTimeStamp: .zero, duration: CMTime(value: 1, timescale: 30),
    frameProperties: nil, sourceFrameRefcon: nil, infoFlagsOut: nil) == noErr)
precondition(VTCompressionSessionCompleteFrames(encoder, untilPresentationTimeStamp: .invalid) == noErr)
VTCompressionSessionInvalidate(encoder)
precondition(!encoded.data.isEmpty && encoded.data.count < 50_000)
FileHandle.standardOutput.write(encoded.data)
