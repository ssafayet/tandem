import AVFoundation
import ScreenCaptureKit

/// Maps host-clock timestamps onto the session timeline: origin at start, pauses removed.
/// Accessed only on `mediaQueue`.
struct SessionTimeline {
    private(set) var origin: CMTime?
    private(set) var pauses: [(start: CMTime, end: CMTime?)] = []

    var isPaused: Bool { pauses.last.map { $0.end == nil } ?? false }

    mutating func start(at t: CMTime) { if origin == nil { origin = t } }
    mutating func pause(at t: CMTime) { if origin != nil, !isPaused { pauses.append((t, nil)) } }
    mutating func resume(at t: CMTime) {
        if isPaused { pauses[pauses.count - 1].end = max(t, pauses[pauses.count - 1].start) }
    }

    /// Session time for a host time, or nil if it falls before start or inside a pause.
    func map(_ t: CMTime) -> CMTime? {
        guard let origin, t >= origin else { return nil }
        var removed = CMTime.zero
        for p in pauses {
            if t < p.start { break }
            guard let end = p.end, t >= end else { return nil }
            removed = removed + (end - p.start)
        }
        return t - origin - removed
    }

    func active(at now: CMTime) -> CMTime {
        guard let origin else { return .zero }
        var removed = CMTime.zero
        for p in pauses {
            let end = p.end ?? now
            removed = removed + (min(end, now) - p.start)
        }
        return max(.zero, now - origin - removed)
    }
}

func hostNow() -> CMTime { CMClockGetTime(CMClockGetHostTimeClock()) }

final class RecordingSession: NSObject, SCStreamOutput, SCStreamDelegate {
    let id: String
    private let params: PrepareSessionParams
    private let devices: DeviceHub
    private let bubble: CameraBubble
    private let projectDir: URL

    private var stream: SCStream?
    private var writers: [TrackKind: SegmentWriter] = [:]
    private var timeline = SessionTimeline() // mediaQueue only
    private var micMuted = false // mediaQueue only
    private var phase: Phase = .idle
    private var firstSeen = Set<TrackKind>() // mediaQueue only
    private var expected = Set<TrackKind>()
    private var lastScreenFrame: CMSampleBuffer? // mediaQueue only
    private var lastScreenHost: CMTime = .zero // mediaQueue only
    private var keepAlive: DispatchSourceTimer?

    enum Phase { case idle, prepared, recording, stopped }

    var isLive: Bool { phase == .prepared || phase == .recording }
    var isRecording: Bool { phase == .recording }

    init(params: PrepareSessionParams, devices: DeviceHub, bubble: CameraBubble) {
        self.id = params.sessionId
        self.params = params
        self.devices = devices
        self.bubble = bubble
        self.projectDir = URL(fileURLWithPath: params.projectDir, isDirectory: true)
    }

    // MARK: Prepare

    @MainActor
    func prepare() async throws -> PreparedSession {
        guard FileManager.default.isWritableFile(atPath: projectDir.path) else {
            throw HelperError(code: "destinationUnavailable", message: "Cannot write to \(projectDir.path).", action: "chooseFolder")
        }
        let segment = max(1, params.segmentSeconds)
        var result = PreparedSession()

        if let cam = params.camera {
            try devices.acquireCamera(deviceId: cam.deviceId, user: "session", maxHeight: cam.maxHeight, fps: cam.fps)
            guard let fmt = devices.cameraFormat else { throw HelperError.notFound("The camera") }
            result.camera = fmt
            writers[.camera] = try SegmentWriter(
                kind: .camera, projectDir: projectDir, sessionId: id,
                settings: EncoderSettings.video(width: fmt.width, height: fmt.height, fps: fmt.fps, bitsPerPixel: 0.1),
                hint: nil, segmentSeconds: segment)
            expected.insert(.camera)
        }
        if let mic = params.microphone {
            try devices.acquireMic(deviceId: mic.deviceId, user: "session")
            result.microphone = AudioFormat(sampleRate: devices.micSampleRate, channels: 1)
            writers[.microphone] = try SegmentWriter(
                kind: .microphone, projectDir: projectDir, sessionId: id,
                settings: EncoderSettings.aac(sampleRate: devices.micSampleRate, channels: 1, bitrate: 128_000),
                hint: nil, segmentSeconds: segment)
            expected.insert(.microphone)
        }
        if let sc = params.screen {
            let sources = SourceService()
            // Make sure our own windows exist before building the exclusion list.
            bubble.ensurePanel()
            let content = try await sources.content(onScreenOnly: false)
            let (filter, frame, px) = try sources.filter(for: sc.source, in: content)
            let (w, h) = fitEven(px, maxW: sc.maxWidth, maxH: sc.maxHeight)
            let config = SCStreamConfiguration()
            config.width = w
            config.height = h
            config.minimumFrameInterval = CMTime(value: 1, timescale: CMTimeScale(sc.fps))
            config.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
            config.colorMatrix = CGDisplayStream.yCbCrMatrix_ITU_R_709_2
            config.colorSpaceName = CGColorSpace.sRGB
            config.showsCursor = sc.showCursor
            config.queueDepth = 6
            config.scalesToFit = true
            if sc.captureSystemAudio {
                config.capturesAudio = true
                config.excludesCurrentProcessAudio = true
                config.sampleRate = 48_000
                config.channelCount = 2
            }
            let stream = SCStream(filter: filter, configuration: config, delegate: self)
            try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: mediaQueue)
            if sc.captureSystemAudio {
                try stream.addStreamOutput(self, type: .audio, sampleHandlerQueue: mediaQueue)
                writers[.systemAudio] = try SegmentWriter(
                    kind: .systemAudio, projectDir: projectDir, sessionId: id,
                    settings: EncoderSettings.aac(sampleRate: 48_000, channels: 2, bitrate: 160_000),
                    hint: nil, segmentSeconds: segment)
                result.systemAudio = AudioFormat(sampleRate: 48_000, channels: 2)
            }
            writers[.screen] = try SegmentWriter(
                kind: .screen, projectDir: projectDir, sessionId: id,
                settings: EncoderSettings.video(width: w, height: h, fps: sc.fps, bitsPerPixel: 0.12),
                hint: nil, segmentSeconds: segment)
            result.screen = VideoFormat(width: w, height: h, fps: sc.fps)
            result.screenFrame = RectOut(x: frame.minX, y: frame.minY, width: frame.width, height: frame.height)
            expected.insert(.screen)
            self.stream = stream
            do {
                try await stream.startCapture()
            } catch {
                throw HelperError(code: "captureFailed", message: "Screen capture did not start: \(error.localizedDescription)")
            }
            bubble.sessionFrame = frame
        }
        for w in writers.values {
            w.onFailure = { [weak self] kind, error in self?.writerFailed(kind, error) }
        }
        installHandlers()
        try await waitForFirstSamples(timeout: 4)
        phase = .prepared
        return result
    }

    /// Rebuild the display filter so newly created Tandem windows stay excluded.
    @MainActor
    func refreshExclusions() async {
        guard let stream, let sc = params.screen, sc.source.kind == "display", isLive else { return }
        do {
            let sources = SourceService()
            let content = try await sources.content(onScreenOnly: false)
            let (filter, _, _) = try sources.filter(for: sc.source, in: content)
            try await stream.updateContentFilter(filter)
        } catch {
            log("could not refresh capture exclusions: \(error.localizedDescription)")
        }
    }

    private func installHandlers() {
        devices.onCameraFrame = { [weak self] sb in
            guard let self else { return }
            self.firstSeen.insert(.camera)
            self.persist(sb, kind: .camera, host: self.devices.hostTime(sb, session: self.devices.cameraSession))
        }
        devices.onMicSamples = { [weak self] sb in
            guard let self else { return }
            self.firstSeen.insert(.microphone)
            self.persist(sb, kind: .microphone, host: self.devices.hostTime(sb, session: self.devices.micSession))
        }
        devices.onDeviceLost = { [weak self] kind, reason in
            guard let self else { return }
            struct Lost: Encodable { var sessionId: String?; var track: TrackKind; var reason: String }
            if kind == .microphone, self.phase == .recording {
                // Spec: a lost microphone pauses everything until the user decides.
                _ = try? self.pause()
            }
            Output.event("deviceLost", Lost(sessionId: self.id, track: kind, reason: reason))
        }
    }

    /// Spec: validate real frames/samples before reporting ready.
    @MainActor
    private func waitForFirstSamples(timeout: Double) async throws {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            let seen = mediaQueue.sync { firstSeen }
            if expected.isSubset(of: seen) { return }
            try await Task.sleep(nanoseconds: 50_000_000)
        }
        let missing = expected.subtracting(mediaQueue.sync { firstSeen })
        throw HelperError(code: "noFrames",
                          message: "No data arrived from: \(missing.map(\.rawValue).sorted().joined(separator: ", ")).",
                          action: "chooseSource")
    }

    // MARK: Control

    func start() throws -> SessionClock {
        switch phase {
        case .recording: return SessionClock(activeNanos: activeNanos())
        case .prepared: break
        default: throw HelperError.session("Session is not prepared.")
        }
        let now = hostNow()
        mediaQueue.sync {
            timeline.start(at: now)
            lastScreenHost = now
        }
        phase = .recording
        startKeepAlive()
        return SessionClock(activeNanos: 0)
    }

    func pause() throws -> SessionClock {
        guard phase == .recording else { throw HelperError.session("Session is not recording.") }
        let now = hostNow()
        mediaQueue.sync { timeline.pause(at: now) }
        return SessionClock(activeNanos: activeNanos())
    }

    func resume() throws -> SessionClock {
        guard phase == .recording else { throw HelperError.session("Session is not recording.") }
        let now = hostNow()
        mediaQueue.sync { timeline.resume(at: now) }
        return SessionClock(activeNanos: activeNanos())
    }

    func setMicMuted(_ muted: Bool) throws {
        guard isLive else { throw HelperError.session("Session is not active.") }
        mediaQueue.sync { micMuted = muted }
    }

    private func activeNanos() -> Int64 {
        let now = hostNow()
        return mediaQueue.sync { timeline.active(at: now) }.nanos
    }

    @MainActor
    func stop() async throws -> StopResult {
        guard phase == .recording || phase == .prepared else { throw HelperError.session("Session is not recording.") }
        let now = hostNow()
        let active = mediaQueue.sync { () -> Int64 in
            let a = timeline.active(at: now).nanos
            // Close the timeline: later buffers fall into an open pause and are dropped.
            timeline.pause(at: now)
            return a
        }
        phase = .stopped
        keepAlive?.cancel()
        if let stream { try? await stream.stopCapture() }
        stream = nil
        mediaQueue.sync {
            // Hold the last screen frame to the end so the screen track spans the session.
            if let last = lastScreenFrame, let w = writers[.screen] {
                let end = CMTime(nanos: active)
                if let held = retime(last, to: end), w.lastEnd < end { w.append(held) }
            }
        }
        await finishWriters()
        releaseDevices()
        let tracks = writers.values.sorted { $0.kind.rawValue < $1.kind.rawValue }.map {
            TrackSummary(kind: $0.kind, segments: $0.segments, durationNanos: $0.lastEnd.nanos,
                         startOffsetNanos: $0.firstPts?.nanos ?? 0, droppedFrames: $0.dropped)
        }
        if let failed = writers.values.first(where: { $0.failure != nil }), let e = failed.failure {
            throw HelperError.wrap(e, code: "writeFailed")
        }
        return StopResult(activeNanos: active, tracks: tracks)
    }

    @MainActor
    func cancel() async {
        phase = .stopped
        keepAlive?.cancel()
        if let stream { try? await stream.stopCapture() }
        stream = nil
        for w in writers.values { w.cancel() }
        releaseDevices()
    }

    private func finishWriters() async {
        await withTaskGroup(of: Void.self) { group in
            for w in writers.values { group.addTask { await w.finish() } }
        }
    }

    @MainActor
    private func releaseDevices() {
        devices.onCameraFrame = nil
        devices.onMicSamples = nil
        devices.onDeviceLost = nil
        if params.camera != nil { devices.releaseCamera(user: "session") }
        if params.microphone != nil { devices.releaseMic(user: "session") }
        bubble.sessionFrame = nil
    }

    private func writerFailed(_ kind: TrackKind, _ error: Error) {
        struct Failed: Encodable { var sessionId: String; var error: HelperError }
        Output.event("sessionFailed", Failed(sessionId: id, error: HelperError.wrap(error, code: "writeFailed")))
    }

    // MARK: Media path (mediaQueue)

    /// ScreenCaptureKit sends no frames while the screen is still. Repeat the last frame so the
    /// screen track keeps producing keyframes and segments (bounded crash loss, steady seeking).
    private func startKeepAlive() {
        guard writers[.screen] != nil else { return }
        let timer = DispatchSource.makeTimerSource(queue: mediaQueue)
        timer.schedule(deadline: .now() + 0.5, repeating: 0.5)
        timer.setEventHandler { [weak self] in
            guard let self, let last = self.lastScreenFrame else { return }
            let now = hostNow()
            guard (now - self.lastScreenHost).seconds >= 1.0 else { return }
            self.persist(last, kind: .screen, host: now)
        }
        timer.resume()
        keepAlive = timer
    }

    /// Timeline mapping returns nil before start, during pauses and after stop.
    private func persist(_ sb: CMSampleBuffer, kind: TrackKind, host: CMTime) {
        guard let w = writers[kind], let t = timeline.map(host) else { return }
        if kind == .screen { lastScreenHost = host }
        var buffer = sb
        if kind == .microphone, micMuted, let silent = silenced(sb) { buffer = silent }
        guard let retimed = retime(buffer, to: t) else { return }
        w.append(retimed)
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sb: CMSampleBuffer, of type: SCStreamOutputType) {
        guard sb.isValid else { return }
        switch type {
        case .screen:
            guard let attachments = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
                  let raw = attachments.first?[.status] as? Int,
                  SCFrameStatus(rawValue: raw) == .complete else { return }
            firstSeen.insert(.screen)
            lastScreenFrame = sb
            persist(sb, kind: .screen, host: CMSampleBufferGetPresentationTimeStamp(sb))
        case .audio:
            firstSeen.insert(.systemAudio)
            persist(sb, kind: .systemAudio, host: CMSampleBufferGetPresentationTimeStamp(sb))
        default:
            break
        }
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        log("screen stream stopped: \(error.localizedDescription)")
        struct Lost: Encodable { var sessionId: String?; var track: TrackKind; var reason: String }
        mediaQueue.async {
            if self.phase == .recording { self.timeline.pause(at: hostNow()) }
        }
        Output.event("deviceLost", Lost(sessionId: id, track: .screen,
                                        reason: "Screen capture stopped: \(error.localizedDescription)"))
    }
}

/// Copy of a sample buffer with its presentation time moved to `pts`.
func retime(_ sb: CMSampleBuffer, to pts: CMTime) -> CMSampleBuffer? {
    var timing = CMSampleTimingInfo(duration: CMSampleBufferGetDuration(sb), presentationTimeStamp: pts, decodeTimeStamp: .invalid)
    var out: CMSampleBuffer?
    let status = CMSampleBufferCreateCopyWithNewTiming(allocator: nil, sampleBuffer: sb, sampleTimingEntryCount: 1, sampleTimingArray: &timing, sampleBufferOut: &out)
    return status == noErr ? out : nil
}

/// Same audio format and timing, all samples zero. Muted speech never reaches disk.
func silenced(_ sb: CMSampleBuffer) -> CMSampleBuffer? {
    guard let block = CMSampleBufferGetDataBuffer(sb), let fmt = CMSampleBufferGetFormatDescription(sb) else { return nil }
    let length = CMBlockBufferGetDataLength(block)
    var zeroed: CMBlockBuffer?
    guard CMBlockBufferCreateWithMemoryBlock(allocator: nil, memoryBlock: nil, blockLength: length, blockAllocator: nil,
                                             customBlockSource: nil, offsetToData: 0, dataLength: length, flags: 0,
                                             blockBufferOut: &zeroed) == noErr, let zeroed else { return nil }
    guard CMBlockBufferFillDataBytes(with: 0, blockBuffer: zeroed, offsetIntoDestination: 0, dataLength: length) == noErr else { return nil }
    var out: CMSampleBuffer?
    let status = CMAudioSampleBufferCreateReadyWithPacketDescriptions(
        allocator: nil, dataBuffer: zeroed, formatDescription: fmt,
        sampleCount: CMSampleBufferGetNumSamples(sb),
        presentationTimeStamp: CMSampleBufferGetPresentationTimeStamp(sb),
        packetDescriptions: nil, sampleBufferOut: &out)
    return status == noErr ? out : nil
}
