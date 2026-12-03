import AVFoundation
import Accelerate
import CoreImage

/// Every media callback (screen, camera, microphone, system audio) runs on this one serial
/// queue, so pause/resume and timestamp mapping see a single consistent state.
let mediaQueue = DispatchQueue(label: "tandem.media", qos: .userInteractive)

/// Owns the camera and microphone capture sessions and shares them between the bubble,
/// the microphone meter and a recording session.
final class DeviceHub: NSObject, AVCaptureVideoDataOutputSampleBufferDelegate, AVCaptureAudioDataOutputSampleBufferDelegate {

    // MARK: Enumeration

    static func cameras() -> [DeviceInfo] {
        var types: [AVCaptureDevice.DeviceType] = [.builtInWideAngleCamera, .external, .continuityCamera]
        if #available(macOS 15.0, *) {} else { types.append(.deskViewCamera) }
        let found = AVCaptureDevice.DiscoverySession(deviceTypes: types, mediaType: .video, position: .unspecified).devices
        let def = AVCaptureDevice.default(for: .video)?.uniqueID
        return found.filter { $0.isConnected && !$0.isSuspended }
            .map { DeviceInfo(id: $0.uniqueID, name: $0.localizedName, isDefault: $0.uniqueID == def) }
    }

    static func microphones() -> [DeviceInfo] {
        let found = AVCaptureDevice.DiscoverySession(deviceTypes: [.microphone, .external], mediaType: .audio, position: .unspecified).devices
        let def = AVCaptureDevice.default(for: .audio)?.uniqueID
        return found.filter { $0.isConnected }
            .map { DeviceInfo(id: $0.uniqueID, name: $0.localizedName, isDefault: $0.uniqueID == def) }
    }

    // MARK: Camera

    private(set) var cameraSession: AVCaptureSession?
    private(set) var cameraDevice: AVCaptureDevice?
    private(set) var cameraFormat: VideoFormat?
    private var cameraUsers = Set<String>()
    private let cameraOutput = AVCaptureVideoDataOutput()

    /// Set by a recording session; called on `mediaQueue`.
    var onCameraFrame: ((CMSampleBuffer) -> Void)?
    var onMicSamples: ((CMSampleBuffer) -> Void)?
    var onDeviceLost: ((TrackKind, String) -> Void)?

    override init() {
        super.init()
        NotificationCenter.default.addObserver(forName: AVCaptureDevice.wasDisconnectedNotification, object: nil, queue: .main) { [weak self] note in
            guard let self, let dev = note.object as? AVCaptureDevice else { return }
            if dev.uniqueID == self.cameraDevice?.uniqueID {
                self.onDeviceLost?(.camera, "\(dev.localizedName) was disconnected.")
            } else if dev.uniqueID == self.micDevice?.uniqueID {
                self.onDeviceLost?(.microphone, "\(dev.localizedName) was disconnected.")
            }
        }
    }

    /// Open (or reuse) the camera. Different users share one session.
    @discardableResult
    func acquireCamera(deviceId: String, user: String, maxHeight: Int = 720, fps: Int = 30) throws -> AVCaptureSession {
        if let s = cameraSession, cameraDevice?.uniqueID == deviceId {
            cameraUsers.insert(user)
            if !s.isRunning { s.startRunning() }
            return s
        }
        if !cameraUsers.subtracting([user]).isEmpty, cameraSession != nil {
            // Another user holds a different camera; switching is only allowed when idle.
            if cameraUsers.contains("session") {
                throw HelperError.session("The camera cannot change during a recording.")
            }
        }
        stopCamera()
        guard let device = AVCaptureDevice(uniqueID: deviceId) else { throw HelperError.notFound("The selected camera") }
        let session = AVCaptureSession()
        session.beginConfiguration()
        let input: AVCaptureDeviceInput
        do { input = try AVCaptureDeviceInput(device: device) } catch {
            throw HelperError(code: "deviceBusy", message: "\(device.localizedName) could not be opened: \(error.localizedDescription)")
        }
        guard session.canAddInput(input) else { throw HelperError(code: "deviceBusy", message: "\(device.localizedName) is unavailable.") }
        session.addInput(input)
        cameraOutput.videoSettings = [kCVPixelBufferPixelFormatTypeKey as String: kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange]
        cameraOutput.alwaysDiscardsLateVideoFrames = true
        cameraOutput.setSampleBufferDelegate(self, queue: mediaQueue)
        if session.canAddOutput(cameraOutput) { session.addOutput(cameraOutput) }
        session.commitConfiguration()
        configureFormat(device, maxHeight: maxHeight, fps: fps)
        let dims = CMVideoFormatDescriptionGetDimensions(device.activeFormat.formatDescription)
        cameraFormat = VideoFormat(width: Int(dims.width), height: Int(dims.height), fps: fps)
        session.startRunning()
        cameraSession = session
        cameraDevice = device
        cameraUsers.insert(user)
        return session
    }

    func releaseCamera(user: String) {
        cameraUsers.remove(user)
        if cameraUsers.isEmpty { stopCamera() }
    }

    private func stopCamera() {
        mediaQueue.sync { latestCameraFrame = nil }
        cameraSession?.stopRunning()
        if let s = cameraSession {
            s.beginConfiguration()
            s.inputs.forEach { s.removeInput($0) }
            s.outputs.forEach { s.removeOutput($0) }
            s.commitConfiguration()
        }
        cameraSession = nil
        cameraDevice = nil
        cameraFormat = nil
    }

    private func configureFormat(_ device: AVCaptureDevice, maxHeight: Int, fps: Int) {
        let target = Double(fps)
        let candidates = device.formats.filter { f in
            let d = CMVideoFormatDescriptionGetDimensions(f.formatDescription)
            return Int(d.height) <= maxHeight && f.videoSupportedFrameRateRanges.contains { $0.maxFrameRate >= target - 0.5 && $0.minFrameRate <= target + 0.5 }
        }
        let score = { (f: AVCaptureDevice.Format) -> (Int32, Int) in
            let d = CMVideoFormatDescriptionGetDimensions(f.formatDescription)
            let sub = CMFormatDescriptionGetMediaSubType(f.formatDescription)
            return (d.height, sub == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange ? 1 : 0)
        }
        guard let best = candidates.max(by: { score($0) < score($1) }) else { return }
        do {
            try device.lockForConfiguration()
            device.activeFormat = best
            let dur = CMTime(value: 1, timescale: CMTimeScale(fps))
            device.activeVideoMinFrameDuration = dur
            device.activeVideoMaxFrameDuration = dur
            device.unlockForConfiguration()
        } catch {
            log("camera format: \(error.localizedDescription)")
        }
    }

    // MARK: Microphone

    private(set) var micSession: AVCaptureSession?
    private(set) var micDevice: AVCaptureDevice?
    private var micUsers = Set<String>()
    private let micOutput = AVCaptureAudioDataOutput()
    let micSampleRate = 48_000

    func acquireMic(deviceId: String, user: String) throws {
        if let s = micSession, micDevice?.uniqueID == deviceId {
            micUsers.insert(user)
            if !s.isRunning { s.startRunning() }
            return
        }
        if micUsers.contains("session") { throw HelperError.session("The microphone cannot change during a recording.") }
        stopMic()
        guard let device = AVCaptureDevice(uniqueID: deviceId) else { throw HelperError.notFound("The selected microphone") }
        let session = AVCaptureSession()
        session.beginConfiguration()
        let input: AVCaptureDeviceInput
        do { input = try AVCaptureDeviceInput(device: device) } catch {
            throw HelperError(code: "deviceBusy", message: "\(device.localizedName) could not be opened: \(error.localizedDescription)")
        }
        guard session.canAddInput(input) else { throw HelperError(code: "deviceBusy", message: "\(device.localizedName) is unavailable.") }
        session.addInput(input)
        micOutput.audioSettings = [
            AVFormatIDKey: kAudioFormatLinearPCM,
            AVSampleRateKey: micSampleRate,
            AVNumberOfChannelsKey: 1,
            AVLinearPCMBitDepthKey: 32,
            AVLinearPCMIsFloatKey: true,
            AVLinearPCMIsNonInterleaved: false,
            AVLinearPCMIsBigEndianKey: false,
        ]
        micOutput.setSampleBufferDelegate(self, queue: mediaQueue)
        if session.canAddOutput(micOutput) { session.addOutput(micOutput) }
        session.commitConfiguration()
        session.startRunning()
        micSession = session
        micDevice = device
        micUsers.insert(user)
    }

    func releaseMic(user: String) {
        micUsers.remove(user)
        if micUsers.isEmpty { stopMic() }
    }

    private func stopMic() {
        micSession?.stopRunning()
        micSession = nil
        micDevice = nil
    }

    func startMeter(deviceId: String) throws {
        try acquireMic(deviceId: deviceId, user: "meter")
    }

    func stopMeter() {
        releaseMic(user: "meter")
    }

    func releaseAll() {
        cameraUsers.removeAll()
        micUsers.removeAll()
        stopCamera()
        stopMic()
    }

    /// Host-clock time of a buffer from one of our capture sessions.
    func hostTime(_ sb: CMSampleBuffer, session: AVCaptureSession?) -> CMTime {
        let pts = CMSampleBufferGetPresentationTimeStamp(sb)
        guard let clock = session?.synchronizationClock else { return pts }
        return CMSyncConvertTime(pts, from: clock, to: CMClockGetHostTimeClock())
    }

    // MARK: Sample delivery (mediaQueue)

    private var lastMeter = DispatchTime.now()
    private var latestCameraFrame: CVPixelBuffer? // mediaQueue only
    private var snapshotRelease: DispatchWorkItem?
    private lazy var snapshotContext = CIContext(options: [.cacheIntermediates: false])

    /// Small JPEG of the latest camera frame for the setup panel's composition preview.
    @MainActor
    func cameraSnapshot(_ p: CameraSnapshotParams) async throws -> ThumbnailResult {
        if cameraDevice?.uniqueID != p.deviceId || !cameraUsers.contains("snapshot") {
            try acquireCamera(deviceId: p.deviceId, user: "snapshot")
        }
        // Close a snapshot-only camera soon after the preview stops asking.
        snapshotRelease?.cancel()
        let release = DispatchWorkItem { [weak self] in self?.releaseCamera(user: "snapshot") }
        snapshotRelease = release
        DispatchQueue.main.asyncAfter(deadline: .now() + 3, execute: release)

        var frame: CVPixelBuffer?
        for _ in 0..<40 {
            frame = mediaQueue.sync { latestCameraFrame }
            if frame != nil { break }
            try await Task.sleep(nanoseconds: 50_000_000)
        }
        guard let frame else { throw HelperError(code: "noFrames", message: "The camera is not sending images yet.") }
        var image = CIImage(cvPixelBuffer: frame)
        let scale = min(1, CGFloat(p.maxSize) / max(image.extent.width, image.extent.height))
        image = image.transformed(by: CGAffineTransform(scaleX: scale, y: scale))
        guard let data = snapshotContext.jpegRepresentation(of: image, colorSpace: CGColorSpace(name: CGColorSpace.sRGB)!,
                                                            options: [kCGImageDestinationLossyCompressionQuality as CIImageRepresentationOption: 0.7]) else {
            throw HelperError(code: "writeFailed", message: "Could not encode the camera image.")
        }
        let url = URL(fileURLWithPath: p.path)
        try? FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        let tmp = url.appendingPathExtension("tmp")
        try data.write(to: tmp)
        if rename(tmp.path, url.path) != 0 { throw HelperError(code: "writeFailed", message: "Could not save the camera image.") }
        return ThumbnailResult(path: p.path, width: Int(image.extent.width), height: Int(image.extent.height))
    }

    func captureOutput(_ output: AVCaptureOutput, didOutput sampleBuffer: CMSampleBuffer, from connection: AVCaptureConnection) {
        if output === cameraOutput {
            latestCameraFrame = CMSampleBufferGetImageBuffer(sampleBuffer)
            onCameraFrame?(sampleBuffer)
        } else if output === micOutput {
            meter(sampleBuffer)
            onMicSamples?(sampleBuffer)
        }
    }

    private func meter(_ sb: CMSampleBuffer) {
        let now = DispatchTime.now()
        guard now.uptimeNanoseconds - lastMeter.uptimeNanoseconds > 66_000_000 else { return }
        lastMeter = now
        guard let (peak, rms) = audioLevels(sb) else { return }
        struct Level: Encodable { var peakDb: Float; var rmsDb: Float }
        Output.event("micLevel", Level(peakDb: peak, rmsDb: rms))
    }
}

/// Peak and RMS in dBFS for float32 interleaved PCM.
func audioLevels(_ sb: CMSampleBuffer) -> (Float, Float)? {
    var blockBuffer: CMBlockBuffer?
    var abl = AudioBufferList()
    let status = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
        sb, bufferListSizeNeededOut: nil, bufferListOut: &abl, bufferListSize: MemoryLayout<AudioBufferList>.size,
        blockBufferAllocator: nil, blockBufferMemoryAllocator: nil, flags: 0, blockBufferOut: &blockBuffer)
    guard status == noErr, let data = abl.mBuffers.mData else { return nil }
    let count = Int(abl.mBuffers.mDataByteSize) / MemoryLayout<Float>.size
    guard count > 0 else { return nil }
    let ptr = data.assumingMemoryBound(to: Float.self)
    var peak: Float = 0
    var rms: Float = 0
    vDSP_maxmgv(ptr, 1, &peak, vDSP_Length(count))
    vDSP_rmsqv(ptr, 1, &rms, vDSP_Length(count))
    let db = { (v: Float) in v > 0 ? max(-90, 20 * log10(v)) : -90 }
    return (db(peak), db(rms))
}
