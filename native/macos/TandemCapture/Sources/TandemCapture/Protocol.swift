import Foundation

// Swift mirror of crates/tandem-protocol. Field names are camelCase on the wire.

let protocolVersion = 1
let helperVersion = "0.1.0"

struct HelperError: Error, Encodable {
    var code: String
    var message: String
    var recoverable: Bool = true
    var action: String? = nil

    static func unknownMethod(_ m: String) -> HelperError { .init(code: "unknownMethod", message: "Unknown method \(m)") }
    static func invalidParams(_ m: String) -> HelperError { .init(code: "invalidParams", message: m) }
    static func permissionDenied(_ what: String) -> HelperError {
        .init(code: "permissionDenied", message: "\(what) permission is not granted.", action: "openPermissionSettings")
    }
    static func notFound(_ what: String) -> HelperError {
        .init(code: "sourceNotFound", message: "\(what) is no longer available.", action: "chooseSource")
    }
    static func session(_ m: String) -> HelperError { .init(code: "sessionState", message: m) }
    static func internalError(_ m: String) -> HelperError { .init(code: "internal", message: m, recoverable: false) }

    static func wrap(_ error: Error, code: String = "internal") -> HelperError {
        if let e = error as? HelperError { return e }
        return .init(code: code, message: error.localizedDescription)
    }
}

struct Empty: Codable {}

enum PermissionKind: String, Codable { case screen, camera, microphone }
enum PermissionStatus: String, Codable { case granted, denied, notDetermined, restricted, notRequired }

struct Capabilities: Encodable {
    var displayCapture = true
    var windowCapture = true
    var systemAudio = true
    var cameraBubble = true
    var excludeOwnWindows = true
    var hardwareEncoder = true
    var screenPermissionNeedsRelaunch = true
}

struct HelloResult: Encodable {
    var protocolVersion: Int
    var platform = "macos"
    var helperVersion: String
    var osVersion: String
    var capabilities: Capabilities
}

struct Permissions: Encodable {
    var screen: PermissionStatus
    var camera: PermissionStatus
    var microphone: PermissionStatus
}

struct PermissionRequestResult: Encodable {
    var status: PermissionStatus
    var relaunchRequired: Bool
}

struct DisplayInfo: Encodable {
    var id: String
    var name: String
    /// Global desktop points, top-left origin (CoreGraphics), like SCDisplay.frame.
    var x: Int
    var y: Int
    var width: Int
    var height: Int
    var pixelWidth: Int
    var pixelHeight: Int
    var isMain: Bool
}

struct WindowInfo: Encodable {
    var id: String
    var appName: String
    var title: String
    var x: Int
    var y: Int
    var width: Int
    var height: Int
}

struct DeviceInfo: Encodable {
    var id: String
    var name: String
    var isDefault: Bool
}

struct SourcesResult: Encodable {
    var displays: [DisplayInfo]
    var windows: [WindowInfo]
    var cameras: [DeviceInfo]
    var microphones: [DeviceInfo]
}

struct ScreenSource: Codable, Equatable {
    var kind: String // "display" | "window"
    var id: String
}

struct ThumbnailParams: Decodable {
    var source: ScreenSource
    var maxSize: Int
    var path: String
}

struct ThumbnailResult: Encodable {
    var path: String
    var width: Int
    var height: Int
}

enum BubbleShape: String, Codable { case circle, roundedSquare }

struct BubblePlacement: Codable, Equatable {
    var displayId: String?
    var centerX: Double
    var centerY: Double
    var size: Double
}

struct CameraPreviewParams: Decodable {
    var deviceId: String
    var shape: BubbleShape
    var mirrored: Bool
    var placement: BubblePlacement?
}

struct CameraSnapshotParams: Decodable {
    var deviceId: String
    var maxSize: Int
    var path: String
}

struct ScreenCaptureConfig: Decodable {
    var source: ScreenSource
    var maxWidth: Int
    var maxHeight: Int
    var fps: Int
    var showCursor: Bool
    var captureSystemAudio: Bool
}

struct CameraCaptureConfig: Decodable {
    var deviceId: String
    var maxHeight: Int
    var fps: Int
}

struct MicrophoneCaptureConfig: Decodable {
    var deviceId: String
}

struct PrepareSessionParams: Decodable {
    var sessionId: String
    var projectDir: String
    var screen: ScreenCaptureConfig?
    var camera: CameraCaptureConfig?
    var microphone: MicrophoneCaptureConfig?
    var segmentSeconds: Int
}

struct VideoFormat: Encodable { var width: Int; var height: Int; var fps: Int }
struct AudioFormat: Encodable { var sampleRate: Int; var channels: Int }
struct RectOut: Encodable { var x: Double; var y: Double; var width: Double; var height: Double }

struct PreparedSession: Encodable {
    var screen: VideoFormat?
    var camera: VideoFormat?
    var microphone: AudioFormat?
    var systemAudio: AudioFormat?
    var screenFrame: RectOut?
}

struct SessionClock: Encodable { var activeNanos: Int64 }

enum TrackKind: String, Codable, CaseIterable {
    case screen, camera, microphone, systemAudio
    var dirName: String {
        switch self {
        case .screen: return "screen"
        case .camera: return "camera"
        case .microphone: return "microphone"
        case .systemAudio: return "system"
        }
    }
}

struct TrackSummary: Encodable {
    var kind: TrackKind
    var segments: Int
    var durationNanos: Int64
    var startOffsetNanos: Int64
    var droppedFrames: Int
}

struct StopResult: Encodable {
    var activeNanos: Int64
    var tracks: [TrackSummary]
}

struct SessionIdParams: Decodable { var sessionId: String }
struct MuteParams: Decodable { var sessionId: String; var muted: Bool }
struct KindParams: Decodable { var kind: PermissionKind }
struct DeviceParams: Decodable { var deviceId: String }
struct HelloParams: Decodable { var protocolVersion: Int }
struct JobParams: Decodable { var jobId: String }

// MARK: Render plan

struct NRect: Codable {
    var x: Double; var y: Double; var w: Double; var h: Double
    func lerp(_ to: NRect, _ t: Double) -> NRect {
        NRect(x: x + (to.x - x) * t, y: y + (to.y - y) * t, w: w + (to.w - w) * t, h: h + (to.h - h) * t)
    }
}

enum LayerSource: String, Codable { case screen, camera }

struct Layer: Codable {
    var source: LayerSource
    var src: NRect
    var dst: NRect
    var cornerRadius: Double
    var mirror: Bool
    var opacity: Double
}

struct Keyframe: Codable {
    var atNanos: Int64
    var transitionNanos: Int64
    var layers: [Layer]
}

struct AudioMix: Codable { var microphoneGain: Double; var systemAudioGain: Double }

struct RenderPlan: Codable {
    var compositorVersion: Int
    var width: Int
    var height: Int
    var fps: Int
    var background: String
    var sourceStartNanos: Int64
    var durationNanos: Int64
    var screenOffsetNanos: Int64
    var cameraOffsetNanos: Int64
    var keyframes: [Keyframe]
    var audio: AudioMix
    /// Absent in plans from older apps.
    var ink: [InkStroke]?

    /// Must match `RenderPlan::layers_at` in tandem-protocol/src/render.rs.
    func layers(at t: Int64) -> [Layer] {
        guard let idx = keyframes.lastIndex(where: { $0.atNanos - $0.transitionNanos <= t }) else {
            return keyframes.first?.layers ?? []
        }
        let cur = keyframes[idx]
        if idx == 0 || cur.transitionNanos <= 0 || t >= cur.atNanos { return cur.layers }
        let prev = keyframes[idx - 1]
        var p = 1.0 - Double(cur.atNanos - t) / Double(cur.transitionNanos)
        p = easeInOut(min(max(p, 0), 1))
        var out: [Layer] = []
        for layer in cur.layers {
            if let from = prev.layers.first(where: { $0.source == layer.source }) {
                var l = layer
                l.src = from.src.lerp(layer.src, p)
                l.dst = from.dst.lerp(layer.dst, p)
                l.cornerRadius = from.cornerRadius + (layer.cornerRadius - from.cornerRadius) * p
                l.opacity = from.opacity + (layer.opacity - from.opacity) * p
                out.append(l)
            } else {
                var l = layer
                l.opacity *= p
                out.append(l)
            }
        }
        for from in prev.layers where !cur.layers.contains(where: { $0.source == from.source }) {
            var l = from
            l.opacity *= (1 - p)
            out.insert(l, at: 0)
        }
        return out
    }
}

// Ink: must match `InkStroke` in tandem-protocol/src/render.rs.
let inkHoldNanos: Int64 = 3_000_000_000
let inkFadeNanos: Int64 = 600_000_000
let inkHighlighterAlpha = 0.4

enum InkTool: String, Codable { case pen, highlighter }

struct InkPoint: Codable { var x: Double; var y: Double; var tNanos: Int64 }

struct InkStroke: Codable {
    var id: String
    var tool: InkTool
    var color: String
    /// Fraction of the screen source's height.
    var width: Double
    var points: [InkPoint]
    /// Lock mode: stays until cleared. Absent in older plans.
    var persistent: Bool?
    var clearedNanos: Int64?

    /// Nil when the stroke never fades (locked and not cleared).
    var fadeStart: Int64? {
        let natural = persistent == true ? nil : points.last.map { $0.tNanos + inkHoldNanos }
        switch (natural, clearedNanos) {
        case let (n?, c?): return min(n, c)
        case let (n, c): return n ?? c
        }
    }

    func opacity(at t: Int64) -> Double {
        guard let first = points.first, t >= first.tNanos else { return 0 }
        guard let fadeStart, t > fadeStart else { return 1 }
        return min(max(1 - Double(t - fadeStart) / Double(inkFadeNanos), 0), 1)
    }

    func visiblePoints(at t: Int64) -> Int {
        points.firstIndex(where: { $0.tNanos > t }) ?? points.count
    }

    var alpha: Double { tool == .pen ? 1 : inkHighlighterAlpha }
}

func easeInOut(_ t: Double) -> Double {
    t < 0.5 ? 4 * t * t * t : 1 - pow(-2 * t + 2, 3) / 2
}

struct TrackFiles: Decodable {
    var screen: String?
    var camera: String?
    var microphone: String?
    var systemAudio: String?
}

struct ExportParams: Decodable {
    var jobId: String
    var tracks: TrackFiles
    var plan: RenderPlan
    var outputPath: String
    var videoBitrate: Int
    var audioBitrate: Int
}

struct SegmentCommitted: Encodable {
    var sessionId: String
    var track: TrackKind
    var index: Int?
    var file: String
    var startNanos: Int64
    var durationNanos: Int64
    var bytes: Int64
}

// MARK: Output

private struct ResultLine<V: Encodable>: Encodable { var id: Int64; var result: V }
private struct EventLine<V: Encodable>: Encodable { var event: String; var data: V }

/// Serializes every stdout write. stdout carries protocol lines only.
enum Output {
    private static let queue = DispatchQueue(label: "tandem.stdout")
    private static let encoder: JSONEncoder = {
        let e = JSONEncoder()
        e.outputFormatting = [.withoutEscapingSlashes]
        return e
    }()

    static func respond<T: Encodable>(id: Int64, result: T) {
        write(ResultLine(id: id, result: result))
    }

    static func respond(id: Int64, error: HelperError) {
        struct R: Encodable { var id: Int64; var error: HelperError }
        write(R(id: id, error: error))
    }

    static func event<T: Encodable>(_ name: String, _ data: T) {
        write(EventLine(event: name, data: data))
    }

    static func flush() {
        queue.sync {}
    }

    private static func write<T: Encodable>(_ value: T) {
        queue.async {
            guard var data = try? encoder.encode(value) else {
                log("failed to encode \(T.self)")
                return
            }
            data.append(0x0A)
            FileHandle.standardOutput.write(data)
        }
    }
}

func log(_ message: String) {
    FileHandle.standardError.write(Data("[tandem-capture] \(message)\n".utf8))
}

// MARK: Time

let nanosPerSecond: Int64 = 1_000_000_000

import CoreMedia

extension CMTime {
    var nanos: Int64 {
        guard isValid, !isIndefinite else { return 0 }
        return Int64((CMTimeGetSeconds(self) * 1e9).rounded())
    }

    init(nanos: Int64) {
        self = CMTime(value: nanos, timescale: 1_000_000_000)
    }
}
