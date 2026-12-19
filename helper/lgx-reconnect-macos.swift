// lgx-reconnect — AppKit reconnect dialog for the lgx client.
//
// The main client is SDL/Vulkan and does not show this window itself. The
// helper stays visible while the client retries, reads `attempt N` and
// `remaining S` lines on stdin and exits with 2 when the user cancels or
// closes the window.

import AppKit
import Foundation

var profileName = "lgx"
var initialAttempt = 1
var index = 1
while index < CommandLine.arguments.count {
    let arg = CommandLine.arguments[index]
    if arg == "--name", index + 1 < CommandLine.arguments.count {
        profileName = CommandLine.arguments[index + 1]
        index += 1
    } else if arg == "--attempt", index + 1 < CommandLine.arguments.count {
        initialAttempt = Int(CommandLine.arguments[index + 1]) ?? 1
        index += 1
    }
    index += 1
}
if initialAttempt < 1 {
    initialAttempt = 1
}

final class ReconnectController: NSObject, NSApplicationDelegate, NSWindowDelegate {
    let name: String
    var attempt: Int
    var remaining = -1
    var window: NSWindow!
    var status: NSTextField!

    init(name: String, attempt: Int) {
        self.name = name
        self.attempt = attempt
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        let contentRect = NSRect(x: 0, y: 0, width: 440, height: 160)
        window = NSWindow(
            contentRect: contentRect,
            styleMask: [.titled, .closable],
            backing: .buffered,
            defer: false
        )
        window.title = "lgx — \(name)"
        window.level = .floating
        window.isReleasedWhenClosed = false
        window.delegate = self
        window.center()

        let content = window.contentView!

        let title = NSTextField(labelWithString: "Connection lost")
        title.font = NSFont.boldSystemFont(ofSize: 14)
        title.frame = NSRect(x: 20, y: 118, width: 400, height: 22)
        content.addSubview(title)

        status = NSTextField(labelWithString: "")
        status.font = NSFont.systemFont(ofSize: 13)
        status.frame = NSRect(x: 20, y: 76, width: 400, height: 38)
        status.lineBreakMode = .byWordWrapping
        status.maximumNumberOfLines = 2
        content.addSubview(status)

        let bar = NSProgressIndicator(frame: NSRect(x: 20, y: 48, width: 400, height: 16))
        bar.style = .bar
        bar.isIndeterminate = true
        bar.startAnimation(nil)
        content.addSubview(bar)

        let cancel = NSButton(title: "Cancel", target: self, action: #selector(cancel(_:)))
        cancel.frame = NSRect(x: 350, y: 12, width: 70, height: 26)
        cancel.keyEquivalent = "\u{1b}"
        content.addSubview(cancel)

        updateStatus()
        window.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)

        DispatchQueue.global().async { [weak self] in
            self?.readStdin()
        }
    }

    @objc func cancel(_ sender: Any?) {
        exit(2)
    }

    func windowWillClose(_ notification: Notification) {
        exit(2)
    }

    func updateStatus() {
        var text = "Reconnecting… attempt \(attempt)/10"
        if remaining > 0 {
            text += " — retrying in \(remaining) s"
        } else if remaining == 0 {
            text += " — connecting…"
        }
        status.stringValue = text
    }

    func setAttempt(_ value: Int) {
        attempt = value
        remaining = -1
        updateStatus()
    }

    func setRemaining(_ value: Int) {
        remaining = value
        updateStatus()
    }

    func readStdin() {
        var buffer = ""
        while true {
            let chunk = FileHandle.standardInput.availableData
            if chunk.isEmpty {
                DispatchQueue.main.async { exit(2) }
                return
            }
            guard let text = String(data: chunk, encoding: .utf8) else {
                continue
            }
            buffer += text
            while let newline = buffer.firstIndex(of: "\n") {
                let raw = String(buffer[..<newline])
                buffer = String(buffer[buffer.index(after: newline)...])
                let line = raw.trimmingCharacters(in: .whitespacesAndNewlines)
                if line.hasPrefix("attempt "),
                   let value = Int(line.dropFirst("attempt ".count)),
                   value > 0 {
                    DispatchQueue.main.async { [weak self] in self?.setAttempt(value) }
                } else if line.hasPrefix("remaining "),
                          let value = Int(line.dropFirst("remaining ".count)),
                          value >= 0 {
                    DispatchQueue.main.async { [weak self] in self?.setRemaining(value) }
                }
            }
        }
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)
let controller = ReconnectController(name: profileName, attempt: initialAttempt)
app.delegate = controller
app.run()
