//! Privacy settings. Windows has no prompt for desktop apps: screen capture needs no
//! permission, and camera/microphone access is either allowed or switched off in Settings.
//! The switches live under the capability access manager's consent store.

use tandem_protocol::{PermissionKind, PermissionRequestResult, PermissionStatus, Permissions};
use windows::core::w;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use crate::util::{err_action, from_wide, wide, Result};

const STORE: &str = r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore";

/// A REG_SZ value, or None.
pub fn reg_string(root: HKEY, key: &str, value: &str) -> Option<String> {
    let (k, v) = (wide(key), wide(value));
    let mut buf = vec![0u16; 512];
    let mut len = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegGetValueW(
            root,
            windows::core::PCWSTR(k.as_ptr()),
            windows::core::PCWSTR(v.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    (rc == ERROR_SUCCESS).then(|| from_wide(&buf))
}

fn status(capability: &str) -> PermissionStatus {
    let deny = |root: HKEY, key: String| reg_string(root, &key, "Value").is_some_and(|v| v.eq_ignore_ascii_case("Deny"));
    // Machine-wide off (an administrator or policy decided): the user cannot change it here.
    if deny(HKEY_LOCAL_MACHINE, format!(r"{STORE}\{capability}")) {
        return PermissionStatus::Restricted;
    }
    // "Let apps access your camera" off, or "Let desktop apps access your camera" off.
    if deny(HKEY_CURRENT_USER, format!(r"{STORE}\{capability}"))
        || deny(HKEY_CURRENT_USER, format!(r"{STORE}\{capability}\NonPackaged"))
    {
        return PermissionStatus::Denied;
    }
    PermissionStatus::Granted
}

pub fn check() -> Permissions {
    Permissions {
        screen: PermissionStatus::NotRequired,
        camera: status("webcam"),
        microphone: status("microphone"),
    }
}

pub fn request(kind: PermissionKind) -> PermissionRequestResult {
    let p = check();
    let status = match kind {
        PermissionKind::Screen => p.screen,
        PermissionKind::Camera => p.camera,
        PermissionKind::Microphone => p.microphone,
    };
    PermissionRequestResult { status, relaunch_required: false }
}

pub fn open_settings(kind: PermissionKind) {
    let uri = match kind {
        PermissionKind::Screen => w!("ms-settings:privacy-graphicsCaptureProgrammatic"),
        PermissionKind::Camera => w!("ms-settings:privacy-webcam"),
        PermissionKind::Microphone => w!("ms-settings:privacy-microphone"),
    };
    unsafe {
        ShellExecuteW(None, w!("open"), uri, None, None, SW_SHOWNORMAL);
    }
}

pub fn require_camera() -> Result<()> {
    if check().camera.usable() {
        Ok(())
    } else {
        Err(err_action("permissionDenied", "Camera access is turned off in Windows privacy settings.", "openPermissionSettings"))
    }
}

pub fn require_microphone() -> Result<()> {
    if check().microphone.usable() {
        Ok(())
    } else {
        Err(err_action(
            "permissionDenied",
            "Microphone access is turned off in Windows privacy settings.",
            "openPermissionSettings",
        ))
    }
}

const VERSION_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

pub fn os_build() -> u32 {
    reg_string(HKEY_LOCAL_MACHINE, VERSION_KEY, "CurrentBuild").and_then(|b| b.parse().ok()).unwrap_or(0)
}

/// "Windows 11 24H2 (build 26100)". ProductName still says Windows 10 on Windows 11.
pub fn os_version() -> String {
    let build = os_build();
    let name = if build >= 22000 { "Windows 11" } else { "Windows 10" };
    match reg_string(HKEY_LOCAL_MACHINE, VERSION_KEY, "DisplayVersion") {
        Some(v) => format!("{name} {v} (build {build})"),
        None => format!("{name} (build {build})"),
    }
}
