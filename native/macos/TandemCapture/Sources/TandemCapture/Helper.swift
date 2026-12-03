import AppKit
import AVFoundation
import ScreenCaptureKit

/// Reads requests from stdin, runs them one at a time in arrival order, writes responses.
final class Helper {
    private var continuation: AsyncStream<(Int64, String, Data)>.Continuation!
    private let decoder = JSONDecoder()

    let permissions = PermissionService()
    let sources = SourceService()
    let devices = DeviceHub()
    lazy var bubble = CameraBubble(devices: devices)
    private var session: RecordingSession?
    private var exports: [String: Exporter] = [:]

    func start() {
        let stream = AsyncStream<(Int64, String, Data)> { self.continuation = $0 }
        Task { @MainActor in
            for await (id, method, params) in stream {
                await self.handle(id: id, method: method, params: params)
            }
        }
        Thread.detachNewThread { self.readLoop() }
    }

    private func readLoop() {
        while let line = readLine(strippingNewline: true) {
            guard !line.isEmpty else { continue }
            guard let data = line.data(using: .utf8),
                  let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
                  let id = (obj["id"] as? NSNumber)?.int64Value,
                  let method = obj["method"] as? String
            else {
                log("ignoring malformed line: \(line.prefix(200))")
                continue
            }
            let params = (try? JSONSerialization.data(withJSONObject: obj["params"] ?? [String: Any]())) ?? Data("{}".utf8)
            continuation.yield((id, method, params))
        }
        // stdin closed: the app quit or crashed. Keep committed media safe and leave.
        log("stdin closed; shutting down")
        Task { @MainActor in
            await self.shutdown()
            exit(0)
        }
    }

    private func params<T: Decodable>(_ type: T.Type, _ data: Data) throws -> T {
        do { return try decoder.decode(T.self, from: data) } catch {
            throw HelperError.invalidParams("\(T.self): \(error)")
        }
    }

    @MainActor
    private func handle(id: Int64, method: String, params data: Data) async {
        do {
            switch method {
            case "hello":
                let p = try params(HelloParams.self, data)
                if p.protocolVersion != protocolVersion {
                    throw HelperError(code: "protocolMismatch", message: "Helper speaks protocol \(protocolVersion), core sent \(p.protocolVersion)", recoverable: false)
                }
                var caps = Capabilities()
                caps.systemAudio = true // ScreenCaptureKit audio, macOS 13+
                Output.respond(id: id, result: HelloResult(
                    protocolVersion: protocolVersion,
                    helperVersion: helperVersion,
                    osVersion: ProcessInfo.processInfo.operatingSystemVersionString,
                    capabilities: caps))

            case "checkPermissions":
                Output.respond(id: id, result: permissions.check())

            case "requestPermission":
                let p = try params(KindParams.self, data)
                Output.respond(id: id, result: await permissions.request(p.kind))

            case "openPermissionSettings":
                let p = try params(KindParams.self, data)
                permissions.openSettings(p.kind)
                Output.respond(id: id, result: Empty())

            case "listSources":
                try requireScreen()
                Output.respond(id: id, result: try await sources.list())

            case "captureThumbnail":
                try requireScreen()
                let p = try params(ThumbnailParams.self, data)
                Output.respond(id: id, result: try await sources.thumbnail(p))

            case "showCameraPreview":
                let p = try params(CameraPreviewParams.self, data)
                try requireDevice(.video)
                let wasVisible = bubble.isVisible
                try bubble.show(p)
                if !wasVisible, let s = session, s.isLive { await s.refreshExclusions() }
                Output.respond(id: id, result: Empty())

            case "captureCameraSnapshot":
                let p = try params(CameraSnapshotParams.self, data)
                try requireDevice(.video)
                Output.respond(id: id, result: try await devices.cameraSnapshot(p))

            case "hideCameraPreview":
                bubble.hide()
                Output.respond(id: id, result: Empty())

            case "startMicMeter":
                let p = try params(DeviceParams.self, data)
                try requireDevice(.audio)
                try devices.startMeter(deviceId: p.deviceId)
                Output.respond(id: id, result: Empty())

            case "stopMicMeter":
                devices.stopMeter()
                Output.respond(id: id, result: Empty())

            case "prepareSession":
                let p = try params(PrepareSessionParams.self, data)
                if let s = session, s.isLive {
                    throw HelperError.session("Another session (\(s.id)) is still active.")
                }
                if p.screen != nil { try requireScreen() }
                if p.camera != nil { try requireDevice(.video) }
                if p.microphone != nil { try requireDevice(.audio) }
                let s = RecordingSession(params: p, devices: devices, bubble: bubble)
                session = s
                do {
                    let prepared = try await s.prepare()
                    Output.respond(id: id, result: prepared)
                } catch {
                    await s.cancel()
                    session = nil
                    throw error
                }

            case "startSession":
                let s = try live(params(SessionIdParams.self, data).sessionId)
                Output.respond(id: id, result: try s.start())

            case "pauseSession":
                let s = try live(params(SessionIdParams.self, data).sessionId)
                Output.respond(id: id, result: try s.pause())

            case "resumeSession":
                let s = try live(params(SessionIdParams.self, data).sessionId)
                Output.respond(id: id, result: try s.resume())

            case "setMicrophoneMuted":
                let p = try params(MuteParams.self, data)
                try live(p.sessionId).setMicMuted(p.muted)
                Output.respond(id: id, result: Empty())

            case "stopSession":
                let s = try live(params(SessionIdParams.self, data).sessionId)
                let result = try await s.stop()
                session = nil
                Output.respond(id: id, result: result)

            case "cancelSession":
                let p = try params(SessionIdParams.self, data)
                if let s = session, s.id == p.sessionId {
                    await s.cancel()
                    session = nil
                }
                Output.respond(id: id, result: Empty())

            case "startExport":
                let p = try params(ExportParams.self, data)
                let job = Exporter(params: p) { [weak self] in self?.exports[p.jobId] = nil }
                exports[p.jobId] = job
                try await job.start()
                Output.respond(id: id, result: Empty())

            case "cancelExport":
                let p = try params(JobParams.self, data)
                exports[p.jobId]?.cancel()
                Output.respond(id: id, result: Empty())

            case "shutdown":
                Output.respond(id: id, result: Empty())
                await shutdown()
                Output.flush()
                exit(0)

            default:
                throw HelperError.unknownMethod(method)
            }
        } catch {
            Output.respond(id: id, error: HelperError.wrap(error))
        }
    }

    @MainActor
    private func live(_ sessionId: String) throws -> RecordingSession {
        guard let s = session, s.id == sessionId else {
            throw HelperError(code: "sessionNotFound", message: "No session \(sessionId).")
        }
        return s
    }

    private func requireScreen() throws {
        if permissions.check().screen != .granted { throw HelperError.permissionDenied("Screen Recording") }
    }

    private func requireDevice(_ type: AVMediaType) throws {
        if AVCaptureDevice.authorizationStatus(for: type) != .authorized {
            throw HelperError.permissionDenied(type == .video ? "Camera" : "Microphone")
        }
    }

    @MainActor
    func shutdown() async {
        for job in exports.values { job.cancel() }
        if let s = session {
            if s.isRecording { _ = try? await s.stop() } else { await s.cancel() }
            session = nil
        }
        bubble.hide()
        devices.stopMeter()
        devices.releaseAll()
    }
}
