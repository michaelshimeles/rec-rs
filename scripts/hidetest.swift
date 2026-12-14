// Fixture for scripts/selftest.sh (app-hide): one app (dev.rec.hidetest) with
// two solid windows, "Hide Test Script" (magenta) and "Hide Test Keep" (cyan),
// so hiding an app or one window can be measured in the recorded frames.
import AppKit
let app = NSApplication.shared
app.setActivationPolicy(.regular)
func win(_ title: String, _ color: NSColor, _ x: CGFloat) -> NSWindow {
    let w = NSWindow(contentRect: NSRect(x: x, y: 200, width: 360, height: 300),
                     styleMask: [.titled], backing: .buffered, defer: false)
    w.title = title
    w.backgroundColor = color
    w.isReleasedWhenClosed = false
    w.makeKeyAndOrderFront(nil)
    return w
}
let a = win("Hide Test Script", NSColor(srgbRed: 1, green: 0, blue: 1, alpha: 1), 120)
let b = win("Hide Test Keep", NSColor(srgbRed: 0, green: 1, blue: 1, alpha: 1), 520)
_ = (a, b)
// HIDETEST_SOUND=1: a quiet looping sound, to check what hiding does to it.
var sound: NSSound? = nil
if ProcessInfo.processInfo.environment["HIDETEST_SOUND"] != nil {
    sound = NSSound(contentsOfFile: "/System/Library/Sounds/Submarine.aiff", byReference: true)
    sound?.loops = true
    sound?.volume = 0.25
    sound?.play()
}
// Stay in front of other windows (without taking focus), so whatever the
// person at the Mac does during the test, a window that should show does.
Timer.scheduledTimer(withTimeInterval: 0.3, repeats: true) { _ in
    a.orderFrontRegardless()
    b.orderFrontRegardless()
}
app.activate(ignoringOtherApps: true)
app.run()
