import AppKit
import AVFoundation

/// The floating camera preview. It lives in the helper process, which is excluded from
/// capture, so it is never baked into the screen track. Drag to move, scroll/pinch to resize.
/// On release it reports a raw placement; the core snaps it and sends the final placement back.
final class CameraBubble {
    private let devices: DeviceHub
    private var panel: BubblePanel?
    private var view: BubbleView?
    private var deviceId: String?
    private var shape: BubbleShape = .circle
    private var placement: BubblePlacement?

    /// Frame (AppKit global coordinates) of the source being recorded. While set, placements
    /// are normalized to it so the bubble position maps 1:1 onto the recording.
    var sessionFrame: CGRect? {
        didSet { if let p = placement { apply(p, animate: false) } }
    }

    init(devices: DeviceHub) {
        self.devices = devices
    }

    @MainActor
    func show(_ p: CameraPreviewParams) throws {
        if deviceId != p.deviceId {
            if deviceId != nil { devices.releaseCamera(user: "bubble") }
            try devices.acquireCamera(deviceId: p.deviceId, user: "bubble")
            deviceId = p.deviceId
            view?.removeFromSuperview()
            view = nil
        }
        guard let session = devices.cameraSession else { throw HelperError.notFound("The camera") }
        shape = p.shape
        ensurePanel()
        if view == nil {
            let v = BubbleView(session: session)
            v.onMoved = { [weak self] in self?.reportPlacement() }
            v.onResize = { [weak self] factor in self?.resize(by: factor) }
            panel?.contentView = v
            view = v
        }
        view?.mirrored = p.mirrored
        view?.shape = p.shape
        let target = p.placement ?? placement ?? defaultPlacement()
        apply(target, animate: panel?.isVisible == true)
        panel?.orderFrontRegardless()
    }

    var isVisible: Bool { panel?.isVisible ?? false }

    /// Create the (hidden) panel early so the helper owns a window before capture filters are built.
    func ensurePanel() {
        if panel == nil { panel = BubblePanel() }
    }

    @MainActor
    func hide() {
        panel?.orderOut(nil)
        if deviceId != nil { devices.releaseCamera(user: "bubble") }
        deviceId = nil
        view?.removeFromSuperview()
        view = nil
    }

    private func defaultPlacement() -> BubblePlacement {
        BubblePlacement(displayId: nil, centerX: 0.12, centerY: 0.82, size: 0.18)
    }

    /// The rectangle placements are normalized against.
    private func referenceFrame(for p: BubblePlacement?) -> CGRect {
        if let f = sessionFrame { return f }
        if let id = p?.displayId, let screen = NSScreen.screens.first(where: { screenID($0) == id }) {
            return screen.frame
        }
        if let current = panel?.screen { return current.frame }
        return NSScreen.main?.frame ?? CGRect(x: 0, y: 0, width: 1440, height: 900)
    }

    private func apply(_ p: BubblePlacement, animate: Bool) {
        placement = p
        guard let panel else { return }
        let ref = referenceFrame(for: p)
        let d = max(64, p.size * min(ref.width, ref.height))
        let cx = ref.minX + p.centerX * ref.width
        let cy = ref.maxY - p.centerY * ref.height
        let frame = CGRect(x: cx - d / 2, y: cy - d / 2, width: d, height: d).integral
        if animate {
            NSAnimationContext.runAnimationGroup { ctx in
                ctx.duration = NSWorkspace.shared.accessibilityDisplayShouldReduceMotion ? 0 : 0.18
                ctx.timingFunction = CAMediaTimingFunction(name: .easeOut)
                panel.animator().setFrame(frame, display: true)
            }
        } else {
            panel.setFrame(frame, display: true)
        }
    }

    private func resize(by factor: CGFloat) {
        guard var p = placement else { return }
        p.size = min(0.35, max(0.12, p.size * Double(factor)))
        apply(p, animate: false)
        scheduleReport()
    }

    private var reportWork: DispatchWorkItem?
    private func scheduleReport() {
        reportWork?.cancel()
        let work = DispatchWorkItem { [weak self] in self?.reportPlacement() }
        reportWork = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.25, execute: work)
    }

    private func reportPlacement() {
        guard let panel else { return }
        let frame = panel.frame
        let screen = NSScreen.screens.first(where: { $0.frame.contains(CGPoint(x: frame.midX, y: frame.midY)) }) ?? panel.screen
        let ref = sessionFrame ?? screen?.frame ?? frame
        let p = BubblePlacement(
            displayId: sessionFrame == nil ? screen.map(screenID) : nil,
            centerX: (frame.midX - ref.minX) / ref.width,
            centerY: (ref.maxY - frame.midY) / ref.height,
            size: frame.width / min(ref.width, ref.height))
        placement = p
        struct Moved: Encodable { var placement: BubblePlacement }
        Output.event("cameraPreviewMoved", Moved(placement: p))
    }
}

func screenID(_ screen: NSScreen) -> String {
    let n = screen.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber
    return n.map { String($0.uint32Value) } ?? "0"
}

final class BubblePanel: NSPanel {
    init() {
        super.init(contentRect: CGRect(x: 0, y: 0, width: 180, height: 180),
                   styleMask: [.borderless, .nonactivatingPanel], backing: .buffered, defer: false)
        isOpaque = false
        backgroundColor = .clear
        hasShadow = true
        level = .floating
        collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
        isReleasedWhenClosed = false
        hidesOnDeactivate = false
        title = "Tandem Camera"
        setAccessibilityLabel("Camera preview. Drag to move; scroll to resize.")
    }

    override var canBecomeKey: Bool { false }
    override var canBecomeMain: Bool { false }
}

final class BubbleView: NSView {
    private let preview: AVCaptureVideoPreviewLayer
    private let ring = CAShapeLayer()
    private var dragOffset: CGPoint?
    var onMoved: (() -> Void)?
    var onResize: ((CGFloat) -> Void)?

    var mirrored = true {
        didSet {
            if let c = preview.connection, c.isVideoMirroringSupported {
                c.automaticallyAdjustsVideoMirroring = false
                c.isVideoMirrored = mirrored
            }
        }
    }

    var shape: BubbleShape = .circle { didSet { needsLayout = true } }

    init(session: AVCaptureSession) {
        preview = AVCaptureVideoPreviewLayer(session: session)
        super.init(frame: .zero)
        wantsLayer = true
        layer?.backgroundColor = NSColor.clear.cgColor
        preview.videoGravity = .resizeAspectFill
        preview.masksToBounds = true
        preview.backgroundColor = NSColor(calibratedWhite: 0.1, alpha: 1).cgColor
        layer?.addSublayer(preview)
        ring.fillColor = nil
        ring.strokeColor = NSColor(calibratedWhite: 1, alpha: 0.35).cgColor
        ring.lineWidth = 2
        layer?.addSublayer(ring)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func layout() {
        super.layout()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        preview.frame = bounds
        let radius = shape == .circle ? bounds.width / 2 : bounds.width * 0.22
        preview.cornerRadius = radius
        ring.path = CGPath(roundedRect: bounds.insetBy(dx: 1, dy: 1), cornerWidth: max(0, radius - 1), cornerHeight: max(0, radius - 1), transform: nil)
        CATransaction.commit()
    }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }

    override func mouseDown(with event: NSEvent) {
        guard let window else { return }
        let p = NSEvent.mouseLocation
        dragOffset = CGPoint(x: p.x - window.frame.minX, y: p.y - window.frame.minY)
        NSCursor.closedHand.push()
    }

    override func mouseDragged(with event: NSEvent) {
        guard let window, let off = dragOffset else { return }
        let p = NSEvent.mouseLocation
        window.setFrameOrigin(CGPoint(x: p.x - off.x, y: p.y - off.y))
    }

    override func mouseUp(with event: NSEvent) {
        if dragOffset != nil {
            NSCursor.pop()
            dragOffset = nil
            onMoved?()
        }
    }

    override func scrollWheel(with event: NSEvent) {
        let delta = event.hasPreciseScrollingDeltas ? event.scrollingDeltaY / 200 : event.scrollingDeltaY / 20
        onResize?(1 + delta)
    }

    override func magnify(with event: NSEvent) {
        onResize?(1 + event.magnification)
    }

    override func resetCursorRects() {
        addCursorRect(bounds, cursor: .openHand)
    }
}
