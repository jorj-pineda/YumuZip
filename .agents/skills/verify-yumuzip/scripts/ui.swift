// Reads and drives one app window on macOS, named by process ID.
// `yumuzip-verify` compiles and calls this; see ../SKILL.md.
//
// Events are posted to that process alone, so they never move the user's
// pointer, take focus or reach another app. Text is found by reading a capture
// of the window with Vision, because macOS hides the accessibility tree of
// every app while the screen is locked.

import Cocoa
import Vision

func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data((message + "\n").utf8))
    exit(1)
}

struct Window {
    let id: CGWindowID
    let frame: CGRect
}

struct Line {
    let text: String
    /// In points from the window's top left corner.
    let frame: CGRect
}

func window(of pid: pid_t) -> Window? {
    let all = CGWindowListCopyWindowInfo([.optionAll], kCGNullWindowID) as? [[String: Any]] ?? []
    for info in all {
        guard info[kCGWindowOwnerPID as String] as? pid_t == pid,
              info[kCGWindowName as String] as? String == "YumuZip",
              let id = info[kCGWindowNumber as String] as? CGWindowID,
              let bounds = info[kCGWindowBounds as String] as? NSDictionary,
              let frame = CGRect(dictionaryRepresentation: bounds)
        else { continue }
        return Window(id: id, frame: frame)
    }
    return nil
}

func capture(_ window: Window, to path: String) {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: "/usr/sbin/screencapture")
    process.arguments = ["-x", "-o", "-l", String(window.id), path]
    do { try process.run() } catch { fail("screencapture did not start: \(error)") }
    process.waitUntilExit()
    guard process.terminationStatus == 0, FileManager.default.fileExists(atPath: path) else {
        fail("could not capture window \(window.id)")
    }
}

func read(_ window: Window) -> [Line] {
    let path = NSTemporaryDirectory() + "yumuzip-verify-\(getpid()).png"
    defer { try? FileManager.default.removeItem(atPath: path) }
    capture(window, to: path)
    let request = VNRecognizeTextRequest()
    request.recognitionLevel = .accurate
    request.usesLanguageCorrection = false
    do {
        try VNImageRequestHandler(url: URL(fileURLWithPath: path)).perform([request])
    } catch { fail("could not read the window: \(error)") }
    let size = window.frame.size
    return (request.results ?? []).compactMap { result in
        guard let text = result.topCandidates(1).first?.string else { return nil }
        let box = result.boundingBox
        return Line(text: text, frame: CGRect(
            x: box.minX * size.width, y: (1 - box.maxY) * size.height,
            width: box.width * size.width, height: box.height * size.height))
    }.sorted { ($0.frame.minY, $0.frame.minX) < ($1.frame.minY, $1.frame.minX) }
}

/// Lines that read `label` in any case, since Vision mixes up letters such as Z
/// and z, or failing that `label` after an icon, which Vision
/// reads as a few stray characters ("Q Search").
func find(_ label: String, in lines: [Line]) -> [Line] {
    let label = label.lowercased()
    let exact = lines.filter { $0.text.lowercased() == label }
    if !exact.isEmpty { return exact }
    return lines.filter {
        $0.text.lowercased().hasSuffix(" " + label) && $0.text.count <= label.count + 6
    }
}

func describe(_ line: Line) -> String {
    String(format: "%4.0f,%-4.0f %@", line.frame.midX, line.frame.midY, line.text)
}

/// AppKit drops a mouse event sent to a background window unless it carries its
/// place inside that window, which only this unpublished CoreGraphics call sets.
let setWindowLocation: @convention(c) (CGEvent, CGPoint) -> Void = {
    let everyLibrary = UnsafeMutableRawPointer(bitPattern: -2)
    guard let symbol = dlsym(everyLibrary, "CGEventSetWindowLocation") else {
        fail("this macOS has no CGEventSetWindowLocation: use key and type instead of the mouse")
    }
    return unsafeBitCast(symbol, to: (@convention(c) (CGEvent, CGPoint) -> Void).self)
}()

/// Posts a mouse event at `point`, in points from the window's top left corner.
func post(_ event: CGEvent, at point: CGPoint, in window: Window, pid: pid_t) {
    event.location = CGPoint(x: window.frame.minX + point.x, y: window.frame.minY + point.y)
    let id = Int64(window.id)
    event.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: id)
    event.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: id)
    setWindowLocation(event, point)
    event.postToPid(pid)
    usleep(60_000)
}

func post(_ type: NSEvent.EventType, clicks: Int, at point: CGPoint, in window: Window, pid: pid_t) {
    // Made as an NSEvent because that is what gives it a window number.
    let event = NSEvent.mouseEvent(
        with: type, location: CGPoint(x: point.x, y: window.frame.height - point.y),
        modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
        windowNumber: Int(window.id), context: nil, eventNumber: 0, clickCount: clicks, pressure: 1)
    guard let event = event?.cgEvent else { fail("could not make a mouse event") }
    post(event, at: point, in: window, pid: pid)
}

func click(_ point: CGPoint, in window: Window, pid: pid_t, times: Int) {
    post(.mouseMoved, clicks: 0, at: point, in: window, pid: pid)
    for count in 1...times {
        post(.leftMouseDown, clicks: count, at: point, in: window, pid: pid)
        post(.leftMouseUp, clicks: count, at: point, in: window, pid: pid)
    }
}

/// Key codes on a US keyboard.
let keyCodes: [String: CGKeyCode] = [
    "a": 0, "b": 11, "c": 8, "d": 2, "e": 14, "f": 3, "g": 5, "h": 4, "i": 34, "j": 38, "k": 40,
    "l": 37, "m": 46, "n": 45, "o": 31, "p": 35, "q": 12, "r": 15, "s": 1, "t": 17, "u": 32,
    "v": 9, "w": 13, "x": 7, "y": 16, "z": 6,
    "0": 29, "1": 18, "2": 19, "3": 20, "4": 21, "5": 23, "6": 22, "7": 26, "8": 28, "9": 25,
    "[": 33, "]": 30, "/": 44, "=": 24, "-": 27, " ": 49,
    "enter": 36, "tab": 48, "space": 49, "backspace": 51, "escape": 53,
    "left": 123, "right": 124, "down": 125, "up": 126,
]

func post(key code: CGKeyCode, flags: CGEventFlags, text: String?, pid: pid_t) {
    for down in [true, false] {
        guard let event = CGEvent(keyboardEventSource: CGEventSource(stateID: .privateState),
                                  virtualKey: code, keyDown: down)
        else { fail("could not make a key event") }
        // Cmd is let go before the key. winit passes on a release under Cmd only
        // to the focused window, so here the key would stay down and the app
        // would take its next press for auto-repeat.
        event.flags = down ? flags : flags.subtracting(.maskCommand)
        if let text {
            let units = Array(text.utf16)
            event.keyboardSetUnicodeString(stringLength: units.count, unicodeString: units)
        }
        event.postToPid(pid)
        usleep(20_000)
    }
}

func press(_ combo: String, pid: pid_t) {
    var flags: CGEventFlags = []
    let parts = combo.lowercased().split(separator: "+").map(String.init)
    for part in parts.dropLast() {
        switch part {
        case "cmd": flags.insert(.maskCommand)
        case "shift": flags.insert(.maskShift)
        case "alt": flags.insert(.maskAlternate)
        default: fail("unknown modifier: \(part)")
        }
    }
    guard let name = parts.last, let code = keyCodes[name] else {
        fail("unknown key in \"\(combo)\"; known: \(keyCodes.keys.sorted().joined(separator: " "))")
    }
    post(key: code, flags: flags, text: nil, pid: pid)
}

let arguments = Array(CommandLine.arguments.dropFirst())
if arguments == ["session"] {
    let session = CGSessionCopyCurrentDictionary() as? [String: Any] ?? [:]
    let capture = CGPreflightScreenCaptureAccess()
    let events = CGPreflightPostEventAccess()
    print("screen_recording=\(capture) post_events=\(events) "
        + "locked=\(session["CGSSessionScreenIsLocked"] != nil)")
    exit(capture && events ? 0 : 1)
}

guard arguments.count >= 2, let pid = pid_t(arguments[1]) else { fail("usage: ui <command> <pid> ...") }
guard let target = window(of: pid) else { fail("process \(pid) has no YumuZip window") }
let rest = Array(arguments.dropFirst(2))

switch (arguments[0], rest.count) {
case ("window", 0):
    print(target.id)
case ("shot", 1):
    capture(target, to: rest[0])
case ("text", 0):
    read(target).forEach { print(describe($0)) }
case ("click", 1), ("double-click", 1):
    let lines = read(target)
    let matches = find(rest[0], in: lines)
    guard matches.count == 1, let match = matches.first else {
        fail("\"\(rest[0])\" is on screen \(matches.count) times, need 1. On screen:\n"
            + lines.map(describe).joined(separator: "\n"))
    }
    click(CGPoint(x: match.frame.midX, y: match.frame.midY), in: target, pid: pid,
          times: arguments[0] == "click" ? 1 : 2)
case ("wait", 2):
    guard let seconds = TimeInterval(rest[1]) else { fail("not a number of seconds: \(rest[1])") }
    let deadline = Date().addingTimeInterval(seconds)
    while true {
        let lines = read(target)
        if let line = lines.first(where: { $0.text.localizedCaseInsensitiveContains(rest[0]) }) {
            print(describe(line))
            break
        }
        if Date() > deadline {
            fail("\"\(rest[0])\" did not appear in \(rest[1]) s. On screen:\n"
                + lines.map(describe).joined(separator: "\n"))
        }
        usleep(300_000)
    }
case ("key", 1):
    press(rest[0], pid: pid)
case ("type", 1):
    for character in rest[0] {
        post(key: keyCodes[character.lowercased()] ?? 0, flags: [], text: String(character),
             pid: pid)
    }
default:
    fail("unknown command: \(arguments.joined(separator: " "))")
}
