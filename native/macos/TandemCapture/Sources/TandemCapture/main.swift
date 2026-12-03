import AppKit

// tandem-capture: the macOS capture helper. Speaks the Tandem helper protocol (JSON Lines)
// on stdin/stdout; logs go to stderr. Runs as a UI-less accessory app so it can own the
// floating camera bubble.

setvbuf(stdout, nil, _IONBF, 0)
signal(SIGPIPE, SIG_IGN)

/// The helper's lifetime belongs to the app that started it: it ends when stdin closes or on
/// `shutdown`, never on a stray quit Apple Event (which could otherwise cut a recording short).
final class HelperAppDelegate: NSObject, NSApplicationDelegate {
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        FileHandle.standardError.write(Data("[tandem-capture] ignoring quit request; Tandem decides when the helper exits\n".utf8))
        return .terminateCancel
    }
}

let app = NSApplication.shared
let appDelegate = HelperAppDelegate()
app.delegate = appDelegate
app.setActivationPolicy(.accessory)

let helper = Helper()
helper.start()
app.run()
