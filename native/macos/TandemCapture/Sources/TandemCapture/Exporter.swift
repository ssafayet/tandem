import AVFoundation
import CoreImage

/// Renders a RenderPlan over the per-track files into one MP4 (H.264 + AAC, fast start).
final class Exporter: @unchecked Sendable {
    private let params: ExportParams
    private let onDone: () -> Void
    private var session: AVAssetExportSession?
    private var progressTimer: Timer?
    private var cancelled = false

    init(params: ExportParams, onDone: @escaping () -> Void) {
        self.params = params
        self.onDone = onDone
    }

    func start() async throws {
        let plan = params.plan
        let composition = AVMutableComposition()
        let start = CMTime(nanos: plan.sourceStartNanos)
        let duration = CMTime(nanos: plan.durationNanos)
        let window = CMTimeRange(start: start, duration: duration)
        guard duration > .zero else { throw HelperError.invalidParams("Nothing to export: duration is zero.") }

        /// Insert the part of `path`'s first track of `type` that overlaps the trim window.
        func insert(_ path: String?, _ type: AVMediaType) async throws -> AVMutableCompositionTrack? {
            guard let path else { return nil }
            let asset = AVURLAsset(url: URL(fileURLWithPath: path), options: [AVURLAssetPreferPreciseDurationAndTimingKey: true])
            guard let src = try await asset.loadTracks(withMediaType: type).first else { return nil }
            let range = try await src.load(.timeRange).intersection(window)
            guard range.duration > .zero,
                  let dst = composition.addMutableTrack(withMediaType: type, preferredTrackID: kCMPersistentTrackID_Invalid)
            else { return nil }
            try dst.insertTimeRange(range, of: src, at: range.start - start)
            return dst
        }

        let screen = try await insert(params.tracks.screen, .video)
        let camera = try await insert(params.tracks.camera, .video)
        let mic = try await insert(params.tracks.microphone, .audio)
        let system = try await insert(params.tracks.systemAudio, .audio)
        guard screen != nil || camera != nil else {
            throw HelperError(code: "exportFailed", message: "The recording has no video to export.")
        }

        let instruction = TandemInstruction(
            timeRange: CMTimeRange(start: .zero, duration: duration), plan: plan,
            screenTrack: screen?.trackID, cameraTrack: camera?.trackID)
        let video = AVMutableVideoComposition()
        video.customVideoCompositorClass = TandemCompositor.self
        video.renderSize = CGSize(width: plan.width, height: plan.height)
        video.frameDuration = CMTime(value: 1, timescale: CMTimeScale(max(1, plan.fps)))
        video.instructions = [instruction]
        video.colorPrimaries = AVVideoColorPrimaries_ITU_R_709_2
        video.colorTransferFunction = AVVideoTransferFunction_ITU_R_709_2
        video.colorYCbCrMatrix = AVVideoYCbCrMatrix_ITU_R_709_2

        let mix = AVMutableAudioMix()
        mix.inputParameters = [(mic, plan.audio.microphoneGain), (system, plan.audio.systemAudioGain)].compactMap { track, gain in
            guard let track else { return nil }
            let p = AVMutableAudioMixInputParameters(track: track)
            p.setVolume(Float(min(max(gain, 0), 2)), at: .zero)
            return p
        }

        let preset = AVAssetExportSession.allExportPresets().contains(AVAssetExportPresetHighestQuality)
            ? AVAssetExportPresetHighestQuality : AVAssetExportPreset1920x1080
        guard let export = AVAssetExportSession(asset: composition, presetName: preset) else {
            throw HelperError(code: "exportFailed", message: "Could not create an export session.")
        }
        let out = URL(fileURLWithPath: params.outputPath)
        try? FileManager.default.removeItem(at: out)
        export.outputURL = out
        export.outputFileType = .mp4
        export.videoComposition = video
        export.audioMix = mix
        export.shouldOptimizeForNetworkUse = true
        session = export

        let jobId = params.jobId
        nonisolated(unsafe) let job = export
        progressTimer = Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { _ in
            struct P: Encodable { var jobId: String; var fraction: Double }
            Output.event("exportProgress", P(jobId: jobId, fraction: Double(job.progress)))
        }
        job.exportAsynchronously { [weak self] in
            DispatchQueue.main.async { self?.finished(job) }
        }
    }

    func cancel() {
        cancelled = true
        session?.cancelExport()
    }

    private func finished(_ export: AVAssetExportSession) {
        progressTimer?.invalidate()
        struct Done: Encodable { var jobId: String; var error: HelperError? }
        var error: HelperError?
        switch export.status {
        case .completed:
            break
        case .cancelled:
            error = HelperError(code: "cancelled", message: "Export cancelled.")
        default:
            error = HelperError(code: "exportFailed", message: export.error?.localizedDescription ?? "Export failed.")
        }
        if error != nil { try? FileManager.default.removeItem(atPath: params.outputPath) }
        Output.event("exportFinished", Done(jobId: params.jobId, error: error))
        onDone()
    }
}

final class TandemInstruction: NSObject, AVVideoCompositionInstructionProtocol, @unchecked Sendable {
    let timeRange: CMTimeRange
    let enablePostProcessing = false
    let containsTweening = true
    let requiredSourceTrackIDs: [NSValue]?
    let passthroughTrackID = kCMPersistentTrackID_Invalid
    let plan: RenderPlan
    let screenTrack: CMPersistentTrackID?
    let cameraTrack: CMPersistentTrackID?

    init(timeRange: CMTimeRange, plan: RenderPlan, screenTrack: CMPersistentTrackID?, cameraTrack: CMPersistentTrackID?) {
        self.timeRange = timeRange
        self.plan = plan
        self.screenTrack = screenTrack
        self.cameraTrack = cameraTrack
        requiredSourceTrackIDs = [screenTrack, cameraTrack].compactMap { $0 }.map { NSNumber(value: $0) }
    }
}

/// Draws plan layers with Core Image. No layout decisions happen here.
final class TandemCompositor: NSObject, AVVideoCompositing, @unchecked Sendable {
    private static let colorSpace = CGColorSpace(name: CGColorSpace.itur_709)!
    private let context = CIContext(options: [.workingColorSpace: CGColorSpace(name: CGColorSpace.sRGB)!, .cacheIntermediates: false])
    private let renderQueue = DispatchQueue(label: "tandem.compositor")

    let sourcePixelBufferAttributes: [String: any Sendable]? = [
        kCVPixelBufferPixelFormatTypeKey as String: [kCVPixelFormatType_32BGRA],
        kCVPixelBufferIOSurfacePropertiesKey as String: [String: String](),
    ]
    let requiredPixelBufferAttributesForRenderContext: [String: any Sendable] = [
        kCVPixelBufferPixelFormatTypeKey as String: [kCVPixelFormatType_32BGRA],
        kCVPixelBufferIOSurfacePropertiesKey as String: [String: String](),
    ]

    func renderContextChanged(_ newRenderContext: AVVideoCompositionRenderContext) {}

    func startRequest(_ request: AVAsynchronousVideoCompositionRequest) {
        renderQueue.async {
            autoreleasepool {
                guard let instruction = request.videoCompositionInstruction as? TandemInstruction,
                      let out = request.renderContext.newPixelBuffer() else {
                    request.finish(with: HelperError(code: "exportFailed", message: "Compositor setup failed"))
                    return
                }
                let image = self.compose(instruction, at: request.compositionTime, request: request)
                self.context.render(image, to: out, bounds: CGRect(x: 0, y: 0, width: instruction.plan.width, height: instruction.plan.height), colorSpace: Self.colorSpace)
                request.finish(withComposedVideoFrame: out)
            }
        }
    }

    func cancelAllPendingVideoCompositionRequests() {
        renderQueue.sync {}
    }

    private func compose(_ ins: TandemInstruction, at time: CMTime, request: AVAsynchronousVideoCompositionRequest) -> CIImage {
        let plan = ins.plan
        let W = CGFloat(plan.width), H = CGFloat(plan.height)
        var canvas = CIImage(color: CIColor(cgColor: hexColor(plan.background))).cropped(to: CGRect(x: 0, y: 0, width: W, height: H))
        let layers = plan.layers(at: time.nanos)
        for layer in layers where layer.opacity > 0.001 {
            let trackID = layer.source == .screen ? ins.screenTrack : ins.cameraTrack
            // A missing frame (camera gap) is simply not drawn: never hold a stale face.
            guard let trackID, let buffer = request.sourceFrame(byTrackID: trackID) else { continue }
            var img = CIImage(cvPixelBuffer: buffer)
            let sw = img.extent.width, sh = img.extent.height
            // Plan rects are top-left based; Core Image is bottom-left based.
            let crop = CGRect(x: layer.src.x * sw, y: (1 - layer.src.y - layer.src.h) * sh, width: layer.src.w * sw, height: layer.src.h * sh)
            img = img.cropped(to: crop).transformed(by: CGAffineTransform(translationX: -crop.minX, y: -crop.minY))
            if layer.mirror {
                img = img.transformed(by: CGAffineTransform(scaleX: -1, y: 1).translatedBy(x: -crop.width, y: 0))
            }
            let dst = CGRect(x: layer.dst.x * W, y: (1 - layer.dst.y - layer.dst.h) * H, width: layer.dst.w * W, height: layer.dst.h * H)
            img = img.transformed(by: CGAffineTransform(scaleX: dst.width / crop.width, y: dst.height / crop.height))
                .transformed(by: CGAffineTransform(translationX: dst.minX, y: dst.minY))
                .cropped(to: dst)
            let radius = layer.cornerRadius * min(dst.width, dst.height)
            if radius > 0.5 || layer.opacity < 0.999 {
                let mask = roundedMask(dst, radius: radius, opacity: layer.opacity)
                canvas = img.applyingFilter("CIBlendWithMask", parameters: [kCIInputBackgroundImageKey: canvas, kCIInputMaskImageKey: mask])
            } else {
                canvas = img.composited(over: canvas)
            }
        }
        if let ink = plan.ink, let screen = layers.first(where: { $0.source == .screen && $0.opacity > 0.001 }),
           let overlay = inkImage(ink, over: screen, at: time.nanos, width: plan.width, height: plan.height) {
            canvas = overlay.composited(over: canvas)
        }
        return canvas
    }

    /// Strokes visible at `t`, drawn through the screen layer and clipped to it.
    /// Nil when nothing is visible, so frames without ink cost nothing.
    private func inkImage(_ ink: [InkStroke], over screen: Layer, at t: Int64, width: Int, height: Int) -> CIImage? {
        let visible = ink.filter { $0.opacity(at: t) > 0.001 && $0.visiblePoints(at: t) > 0 }
        guard !visible.isEmpty,
              let ctx = CGContext(data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: 0,
                                  space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                  bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
        else { return nil }
        let W = CGFloat(width), H = CGFloat(height)
        // Draw in the plan's top-left space.
        ctx.translateBy(x: 0, y: H)
        ctx.scaleBy(x: 1, y: -1)
        let dst = CGRect(x: screen.dst.x * W, y: screen.dst.y * H, width: screen.dst.w * W, height: screen.dst.h * H)
        let radius = min(screen.cornerRadius * min(dst.width, dst.height), min(dst.width, dst.height) / 2)
        ctx.addPath(CGPath(roundedRect: dst, cornerWidth: radius, cornerHeight: radius, transform: nil))
        ctx.clip()
        ctx.setLineCap(.round)
        ctx.setLineJoin(.round)
        let map = { (p: InkPoint) -> CGPoint in
            CGPoint(x: dst.minX + (p.x - screen.src.x) / screen.src.w * dst.width,
                    y: dst.minY + (p.y - screen.src.y) / screen.src.h * dst.height)
        }
        for stroke in visible {
            let pts = stroke.points.prefix(stroke.visiblePoints(at: t)).map(map)
            ctx.setStrokeColor(hexColor(stroke.color).copy(alpha: CGFloat(stroke.alpha * stroke.opacity(at: t) * screen.opacity))
                               ?? hexColor(stroke.color))
            ctx.setLineWidth(max(1, CGFloat(stroke.width) * dst.height / CGFloat(screen.src.h)))
            ctx.addPath(inkPath(pts))
            ctx.strokePath()
        }
        guard let image = ctx.makeImage() else { return nil }
        return CIImage(cgImage: image)
    }

    private func roundedMask(_ rect: CGRect, radius: CGFloat, opacity: Double) -> CIImage {
        let gen = CIFilter(name: "CIRoundedRectangleGenerator", parameters: [
            "inputExtent": CIVector(cgRect: rect),
            "inputRadius": radius,
            "inputColor": CIColor(red: CGFloat(opacity), green: CGFloat(opacity), blue: CGFloat(opacity)),
        ])
        return gen?.outputImage ?? CIImage(color: .white).cropped(to: rect)
    }
}

/// Quadratic curves through the midpoints of consecutive points (the shared ink path rule).
func inkPath(_ pts: [CGPoint]) -> CGPath {
    let path = CGMutablePath()
    guard let first = pts.first else { return path }
    path.move(to: first)
    if pts.count == 1 {
        path.addLine(to: first) // a dot, thanks to round caps
    } else if pts.count == 2 {
        path.addLine(to: pts[1])
    } else {
        for i in 1..<(pts.count - 1) {
            let mid = CGPoint(x: (pts[i].x + pts[i + 1].x) / 2, y: (pts[i].y + pts[i + 1].y) / 2)
            path.addQuadCurve(to: mid, control: pts[i])
        }
        path.addLine(to: pts[pts.count - 1])
    }
    return path
}

func hexColor(_ hex: String) -> CGColor {
    var s = hex.trimmingCharacters(in: .whitespaces)
    if s.hasPrefix("#") { s.removeFirst() }
    guard s.count == 6, let v = UInt32(s, radix: 16) else { return CGColor(gray: 0, alpha: 1) }
    return CGColor(srgbRed: CGFloat((v >> 16) & 0xFF) / 255, green: CGFloat((v >> 8) & 0xFF) / 255, blue: CGFloat(v & 0xFF) / 255, alpha: 1)
}
