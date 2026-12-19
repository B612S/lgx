// lgx-resize — AppKit display-mode dialog for the lgx client.
//
// Exits with 0 (change), 1 (change and save) or 2 (cancel), matching the
// Linux Qt helper.

import AppKit
import Foundation

var profileName = "lgx"
var oldMode = ""
var newMode = ""
var index = 1
while index < CommandLine.arguments.count {
    let arg = CommandLine.arguments[index]
    if index + 1 >= CommandLine.arguments.count {
        break
    }
    let value = CommandLine.arguments[index + 1]
    if arg == "--name" {
        profileName = value
        index += 1
    } else if arg == "--old" {
        oldMode = value
        index += 1
    } else if arg == "--new" {
        newMode = value
        index += 1
    }
    index += 1
}

let app = NSApplication.shared
app.setActivationPolicy(.accessory)

let alert = NSAlert()
alert.messageText = "Display parameters changed"
alert.informativeText = "\(oldMode) → \(newMode)\nResize the window to the new mode?"
alert.alertStyle = .question
let change = alert.addButton(withTitle: "Change")
_ = alert.addButton(withTitle: "Change and save")
let cancel = alert.addButton(withTitle: "Cancel")
change.keyEquivalent = "\r"
cancel.keyEquivalent = "\u{1b}"
alert.window.title = "lgx — \(profileName)"
app.activate(ignoringOtherApps: true)

switch alert.runModal() {
case .alertFirstButtonReturn:
    exit(0)
case .alertSecondButtonReturn:
    exit(1)
default:
    exit(2)
}
