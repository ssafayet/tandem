import AVFoundation

/// Encodes one track into fragmented-MP4 segments: `init.mp4` then `seg-00000.m4s`, …
///
/// Each file is written to `<name>.part`, fsynced and renamed, and only then reported as
/// committed. Concatenating init + segments in order yields a playable MP4 (done in Rust).
final class SegmentWriter: NSObject, AVAssetWriterDelegate, @unchecked Sendable {
    let kind: TrackKind
    private let dir: URL
    private let projectDir: URL
    private let sessionId: String
    private let writer: AVAssetWriter
    private let input: AVAssetWriterInput
    private var nextIndex = 0
    private(set) var appended = 0
    private(set) var dropped = 0
    private(set) var firstPts: CMTime?
    private(set) var lastEnd: CMTime = .zero
    private var lastPts: CMTime = .negativeInfinity
    private(set) var failure: Error?
    var onFailure: ((TrackKind, Error) -> Void)?

    init(kind: TrackKind, projectDir: URL, sessionId: String, settings: [String: Any], hint: CMFormatDescription?, segmentSeconds: Int) throws {
        self.kind = kind
        self.projectDir = projectDir
        self.sessionId = sessionId
        dir = projectDir.appendingPathComponent("tracks/\(kind.dirName)", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        writer = AVAssetWriter(contentType: .mpeg4Movie)
        writer.outputFileTypeProfile = .mpeg4AppleHLS
        writer.preferredOutputSegmentInterval = CMTime(seconds: Double(segmentSeconds), preferredTimescale: 1)
        writer.initialSegmentStartTime = .zero
        let mediaType: AVMediaType = (kind == .screen || kind == .camera) ? .video : .audio
        input = AVAssetWriterInput(mediaType: mediaType, outputSettings: settings, sourceFormatHint: hint)
        input.expectsMediaDataInRealTime = true
        super.init()
        writer.delegate = self
        guard writer.canAdd(input) else {
            throw HelperError(code: "encoderFailed", message: "Cannot configure the \(kind.rawValue) encoder.")
        }
        writer.add(input)
        guard writer.startWriting() else {
            throw HelperError(code: "encoderFailed", message: "The \(kind.rawValue) encoder did not start: \(writer.error?.localizedDescription ?? "unknown error")")
        }
        writer.startSession(atSourceTime: .zero)
    }

    /// Append a buffer already retimed onto the session timeline. Called on `mediaQueue`.
    func append(_ sb: CMSampleBuffer) {
        guard failure == nil, writer.status == .writing else { return }
        let pts = CMSampleBufferGetPresentationTimeStamp(sb)
        // Encoders need strictly increasing timestamps; a late buffer is dropped, not fatal.
        guard pts > lastPts else {
            dropped += 1
            return
        }
        guard input.isReadyForMoreMediaData else {
            dropped += 1
            return
        }
        if input.append(sb) {
            lastPts = pts
            if firstPts == nil { firstPts = pts }
            let end = pts + CMSampleBufferGetDuration(sb)
            if end.isValid, end > lastEnd { lastEnd = end }
            else if pts > lastEnd { lastEnd = pts }
            appended += 1
        } else if writer.status == .failed {
            fail(writer.error ?? HelperError(code: "encoderFailed", message: "Encoder stopped"))
        }
    }

    func finish() async {
        if writer.status == .writing {
            input.markAsFinished()
            await writer.finishWriting()
        } else if writer.status == .unknown {
            writer.cancelWriting()
        }
        if writer.status == .failed, failure == nil, let e = writer.error { fail(e) }
    }

    func cancel() {
        if writer.status == .writing { writer.cancelWriting() }
    }

    var segments: Int { nextIndex }

    private func fail(_ error: Error) {
        guard failure == nil else { return }
        failure = error
        log("\(kind.rawValue) writer failed: \(error.localizedDescription)")
        onFailure?(kind, error)
    }

    // MARK: AVAssetWriterDelegate

    func assetWriter(_ writer: AVAssetWriter, didOutputSegmentData segmentData: Data, segmentType: AVAssetSegmentType, segmentReport: AVAssetSegmentReport?) {
        let name: String
        var index: Int? = nil
        switch segmentType {
        case .initialization:
            name = "init.mp4"
        case .separable:
            index = nextIndex
            name = String(format: "seg-%05d.m4s", nextIndex)
            nextIndex += 1
        @unknown default:
            return
        }
        let url = dir.appendingPathComponent(name)
        do {
            try writeDurably(segmentData, to: url)
        } catch {
            fail(HelperError(code: "writeFailed", message: "Could not save \(name): \(error.localizedDescription)", action: "checkDisk"))
            return
        }
        var start: Int64 = 0
        var duration: Int64 = 0
        if let report = segmentReport?.trackReports.first {
            start = report.earliestPresentationTimeStamp.nanos
            duration = report.duration.nanos
        }
        Output.event("segmentCommitted", SegmentCommitted(
            sessionId: sessionId, track: kind, index: index,
            file: "tracks/\(kind.dirName)/\(name)",
            startNanos: start, durationNanos: duration, bytes: Int64(segmentData.count)))
    }
}

/// Write to `<url>.part`, fsync, then rename into place.
func writeDurably(_ data: Data, to url: URL) throws {
    let part = url.appendingPathExtension("part")
    FileManager.default.createFile(atPath: part.path, contents: nil)
    let handle = try FileHandle(forWritingTo: part)
    do {
        try handle.write(contentsOf: data)
        try handle.synchronize()
        try handle.close()
    } catch {
        try? handle.close()
        try? FileManager.default.removeItem(at: part)
        throw error
    }
    if rename(part.path, url.path) != 0 {
        throw NSError(domain: NSPOSIXErrorDomain, code: Int(errno))
    }
}

enum EncoderSettings {
    static func video(width: Int, height: Int, fps: Int, bitsPerPixel: Double) -> [String: Any] {
        let bitrate = Int(Double(width * height * fps) * bitsPerPixel)
        return [
            AVVideoCodecKey: AVVideoCodecType.h264,
            AVVideoWidthKey: width,
            AVVideoHeightKey: height,
            AVVideoColorPropertiesKey: [
                AVVideoColorPrimariesKey: AVVideoColorPrimaries_ITU_R_709_2,
                AVVideoTransferFunctionKey: AVVideoTransferFunction_ITU_R_709_2,
                AVVideoYCbCrMatrixKey: AVVideoYCbCrMatrix_ITU_R_709_2,
            ],
            AVVideoCompressionPropertiesKey: [
                AVVideoAverageBitRateKey: bitrate,
                AVVideoExpectedSourceFrameRateKey: fps,
                AVVideoMaxKeyFrameIntervalKey: fps * 2,
                AVVideoMaxKeyFrameIntervalDurationKey: 2,
                AVVideoAllowFrameReorderingKey: false,
                AVVideoProfileLevelKey: AVVideoProfileLevelH264HighAutoLevel,
            ],
        ]
    }

    static func aac(sampleRate: Int, channels: Int, bitrate: Int) -> [String: Any] {
        [
            AVFormatIDKey: kAudioFormatMPEG4AAC,
            AVSampleRateKey: sampleRate,
            AVNumberOfChannelsKey: channels,
            AVEncoderBitRateKey: bitrate,
        ]
    }
}
