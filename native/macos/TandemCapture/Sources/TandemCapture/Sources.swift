import AppKit
import AVFoundation
import ScreenCaptureKit
import UniformTypeIdentifiers

/// Our own processes: the helper and the Tandem app that spawned it. Never captured or listed.
enum OwnProcesses {
    static let pids: Set<pid_t> = [getpid(), getppid()]
    static let bundlePrefix = "app.tandem."

    static func isOwn(_ app: SCRunningApplication?) -> Bool {
        guard let app else { return false }
        return pids.contains(app.processID) || app.bundleIdentifier.hasPrefix(bundlePrefix)
    }

    static func excluded(in content: SCShareableContent) -> [SCRunningApplication] {
        content.applications.filter { isOwn($0) }
    }
}

/// Convert a CoreGraphics global rect (top-left origin) to AppKit global coordinates.
func cgToCocoa(_ r: CGRect) -> CGRect {
    let primaryHeight = NSScreen.screens.first?.frame.height ?? r.maxY
    return CGRect(x: r.minX, y: primaryHeight - r.maxY, width: r.width, height: r.height)
}

func screenName(for displayID: CGDirectDisplayID) -> String {
    for screen in NSScreen.screens {
        if let n = screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber,
           n.uint32Value == displayID {
            return screen.localizedName
        }
    }
    return "Display \(displayID)"
}

func pixelSize(of displayID: CGDirectDisplayID, fallback: CGSize) -> CGSize {
    if let mode = CGDisplayCopyDisplayMode(displayID) {
        return CGSize(width: mode.pixelWidth, height: mode.pixelHeight)
    }
    return fallback
}

/// Fit `size` inside `maxW × maxH` (box oriented to the size), even dimensions, never upscaled.
func fitEven(_ size: CGSize, maxW: Int, maxH: Int) -> (Int, Int) {
    let landscape = size.width >= size.height
    let bw = CGFloat(landscape ? max(maxW, maxH) : min(maxW, maxH))
    let bh = CGFloat(landscape ? min(maxW, maxH) : max(maxW, maxH))
    let scale = min(1, min(bw / size.width, bh / size.height))
    let even = { (v: CGFloat) in max(2, Int((v * scale / 2).rounded()) * 2) }
    return (even(size.width), even(size.height))
}

private let hiddenApps: Set<String> = [
    "com.apple.dock", "com.apple.WindowManager", "com.apple.controlcenter",
    "com.apple.notificationcenterui", "com.apple.Spotlight", "com.apple.wallpaper.agent",
    "com.apple.screencaptureui", "com.apple.systemuiserver",
]

final class SourceService {
    /// `onScreenOnly: false` also sees apps whose windows are hidden, which matters for exclusion.
    func content(onScreenOnly: Bool = true) async throws -> SCShareableContent {
        do {
            return try await SCShareableContent.excludingDesktopWindows(true, onScreenWindowsOnly: onScreenOnly)
        } catch {
            throw HelperError.permissionDenied("Screen Recording")
        }
    }

    func list() async throws -> SourcesResult {
        let content = try await content()
        let mainID = CGMainDisplayID()
        let displays = content.displays.map { d -> DisplayInfo in
            let px = pixelSize(of: d.displayID, fallback: CGSize(width: d.width, height: d.height))
            return DisplayInfo(id: String(d.displayID), name: screenName(for: d.displayID),
                               x: Int(d.frame.minX), y: Int(d.frame.minY),
                               width: d.width, height: d.height,
                               pixelWidth: Int(px.width), pixelHeight: Int(px.height),
                               isMain: d.displayID == mainID)
        }
        let windows = content.windows.compactMap { w -> WindowInfo? in
            guard w.isOnScreen, w.windowLayer == 0, w.frame.width >= 120, w.frame.height >= 80,
                  let app = w.owningApplication, !OwnProcesses.isOwn(app),
                  !hiddenApps.contains(app.bundleIdentifier) else { return nil }
            let title = w.title ?? ""
            return WindowInfo(id: String(w.windowID), appName: app.applicationName,
                              title: title.isEmpty ? app.applicationName : title,
                              x: Int(w.frame.minX), y: Int(w.frame.minY),
                              width: Int(w.frame.width), height: Int(w.frame.height))
        }
        return SourcesResult(displays: displays, windows: windows,
                             cameras: DeviceHub.cameras(), microphones: DeviceHub.microphones())
    }

    /// Content filter for a source, always excluding Tandem's own windows.
    func filter(for source: ScreenSource, in content: SCShareableContent) throws -> (SCContentFilter, CGRect, CGSize) {
        switch source.kind {
        case "display":
            guard let d = content.displays.first(where: { String($0.displayID) == source.id }) else {
                throw HelperError.notFound("The selected display")
            }
            let f = SCContentFilter(display: d, excludingApplications: OwnProcesses.excluded(in: content), exceptingWindows: [])
            let px = pixelSize(of: d.displayID, fallback: CGSize(width: d.width, height: d.height))
            return (f, cgToCocoa(d.frame), px)
        case "window":
            guard let w = content.windows.first(where: { String($0.windowID) == source.id }) else {
                throw HelperError.notFound("The selected window")
            }
            let f = SCContentFilter(desktopIndependentWindow: w)
            let scale = CGFloat(f.pointPixelScale)
            return (f, cgToCocoa(w.frame), CGSize(width: w.frame.width * scale, height: w.frame.height * scale))
        default:
            throw HelperError.invalidParams("Unknown source kind \(source.kind)")
        }
    }

    func thumbnail(_ p: ThumbnailParams) async throws -> ThumbnailResult {
        let content = try await content()
        let (filter, _, px) = try filter(for: p.source, in: content)
        let (w, h) = fitEven(px, maxW: p.maxSize, maxH: p.maxSize)
        let config = SCStreamConfiguration()
        config.width = w
        config.height = h
        config.showsCursor = false
        config.capturesAudio = false
        let image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config)
        let url = URL(fileURLWithPath: p.path)
        try? FileManager.default.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        guard let dest = CGImageDestinationCreateWithURL(url as CFURL, UTType.png.identifier as CFString, 1, nil) else {
            throw HelperError(code: "writeFailed", message: "Cannot write \(p.path)")
        }
        CGImageDestinationAddImage(dest, image, nil)
        guard CGImageDestinationFinalize(dest) else {
            throw HelperError(code: "writeFailed", message: "Cannot write \(p.path)")
        }
        return ThumbnailResult(path: p.path, width: image.width, height: image.height)
    }
}
