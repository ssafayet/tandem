import AppKit
import AVFoundation
import CoreGraphics

/// Reads and requests the three privacy permissions. Checking never shows a prompt.
final class PermissionService {
    private let askedScreenKey = "screenPermissionRequested"

    func check() -> Permissions {
        Permissions(screen: screenStatus(), camera: deviceStatus(.video), microphone: deviceStatus(.audio))
    }

    private func screenStatus() -> PermissionStatus {
        if CGPreflightScreenCaptureAccess() { return .granted }
        // macOS cannot tell "denied" from "never asked"; remember whether we asked.
        return UserDefaults.standard.bool(forKey: askedScreenKey) ? .denied : .notDetermined
    }

    private func deviceStatus(_ type: AVMediaType) -> PermissionStatus {
        switch AVCaptureDevice.authorizationStatus(for: type) {
        case .authorized: return .granted
        case .denied: return .denied
        case .restricted: return .restricted
        case .notDetermined: return .notDetermined
        @unknown default: return .denied
        }
    }

    func request(_ kind: PermissionKind) async -> PermissionRequestResult {
        switch kind {
        case .screen:
            if CGPreflightScreenCaptureAccess() {
                return PermissionRequestResult(status: .granted, relaunchRequired: false)
            }
            let alreadyAsked = UserDefaults.standard.bool(forKey: askedScreenKey)
            UserDefaults.standard.set(true, forKey: askedScreenKey)
            // Shows the system prompt the first time only. A grant takes effect after relaunch.
            let granted = CGRequestScreenCaptureAccess()
            if granted { return PermissionRequestResult(status: .granted, relaunchRequired: false) }
            if alreadyAsked { openSettings(.screen) }
            return PermissionRequestResult(status: .denied, relaunchRequired: true)
        case .camera, .microphone:
            let type: AVMediaType = kind == .camera ? .video : .audio
            switch AVCaptureDevice.authorizationStatus(for: type) {
            case .notDetermined:
                let ok = await AVCaptureDevice.requestAccess(for: type)
                return PermissionRequestResult(status: ok ? .granted : .denied, relaunchRequired: false)
            case .denied:
                openSettings(kind)
                return PermissionRequestResult(status: .denied, relaunchRequired: false)
            default:
                return PermissionRequestResult(status: deviceStatus(type), relaunchRequired: false)
            }
        }
    }

    func openSettings(_ kind: PermissionKind) {
        let anchor: String
        switch kind {
        case .screen: anchor = "Privacy_ScreenCapture"
        case .camera: anchor = "Privacy_Camera"
        case .microphone: anchor = "Privacy_Microphone"
        }
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(anchor)") {
            NSWorkspace.shared.open(url)
        }
    }
}
