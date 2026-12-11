### Install

1. Download `Tandem-…-macos-arm64.dmg` below (Apple Silicon, macOS 14 or later).
2. Open it and drag **Tandem** to **Applications**.
3. Tandem isn't notarized by Apple yet, so macOS blocks it the first time. Open
   **System Settings → Privacy & Security** and click **Open Anyway** next to the Tandem message.
   Or, in Terminal: `xattr -dr com.apple.quarantine /Applications/Tandem.app`

To check the download: `shasum -a 256 -c Tandem-…-macos-arm64.dmg.sha256`
