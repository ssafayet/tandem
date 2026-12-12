### Install on macOS

1. Download `Tandem-…-macos-arm64.dmg` below (Apple Silicon, macOS 14 or later).
2. Open it and drag **Tandem** to **Applications**.
3. Tandem isn't notarized by Apple yet, so macOS blocks it the first time. Open
   **System Settings → Privacy & Security** and click **Open Anyway** next to the Tandem message.
   Or, in Terminal: `xattr -dr com.apple.quarantine /Applications/Tandem.app`

To check the download: `shasum -a 256 -c Tandem-…-macos-arm64.dmg.sha256`

### Install on Windows

1. Download `Tandem-…-windows-x64-setup.exe` below (Windows 10 version 2004 or later, x64).
2. Run it. It installs for you only and does not need an administrator.
3. The installer isn't signed yet, so SmartScreen may warn about it: click **More info**, then
   **Run anyway**.

To check the download, in PowerShell: `Get-FileHash Tandem-…-windows-x64-setup.exe` and compare
it with the `.sha256` file.
