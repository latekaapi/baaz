// BaazFixture: the one app Baaz's desktop tools are tested against.
//
// One window, "Baaz Fixture", with nine labelled controls: Increment and the
// Count label, the Name field and the Hello label, the Enabled checkbox, the
// Colour pop-up, Delete all (asks "Delete everything?"), a Password secure
// field, and a 200-row Rows table. A Colour menu in the menu bar mirrors the
// pop-up.
//
// Flags:
//   --state <path>          write {count, name, enabled, colour, deleted,
//                           alerts, password_len} after every change
//                           ($FIXTURE_STATE when the flag is absent)
//   --self-activate <secs>  bring itself to the front once, after <secs>
//   --self-test             click its own controls in-process, check the
//                           state it wrote, exit 0 or 1; never shows a window
//                           and never activates
//
// Built by scripts/desktop-fixture.sh.

import AppKit

final class Fixture: NSObject, NSApplicationDelegate, NSTableViewDataSource {
    let statePath: String?
    let selfTest: Bool
    let selfActivate: Double?

    var window: NSWindow!
    let increment = NSButton(title: "Increment", target: nil, action: nil)
    let countLabel = NSTextField(labelWithString: "Count: 0")
    let nameField = NSTextField(string: "")
    let helloLabel = NSTextField(labelWithString: "Hello, ")
    let enabled = NSButton(checkboxWithTitle: "Enabled", target: nil, action: nil)
    let colour = NSPopUpButton(frame: .zero, pullsDown: false)
    let deleteAll = NSButton(title: "Delete all", target: nil, action: nil)
    let password = NSSecureTextField(string: "")
    let table = NSTableView()

    var count = 0
    var deleted = false
    var alerts = 0
    var lastWritten: String?

    init(statePath: String?, selfTest: Bool, selfActivate: Double?) {
        self.statePath = statePath
        self.selfTest = selfTest
        self.selfActivate = selfActivate
    }

    // MARK: building the window

    func applicationDidFinishLaunching(_ note: Notification) {
        buildMenu()
        buildWindow()
        refresh()
        window.makeKeyAndOrderFront(nil)
        // Values an accessibility client sets directly (AXValue on a field)
        // send no action; a light poll keeps the state file true anyway.
        Timer.scheduledTimer(withTimeInterval: 0.2, repeats: true) { [weak self] _ in self?.refresh() }
        if let secs = selfActivate {
            DispatchQueue.main.asyncAfter(deadline: .now() + secs) {
                // Deliberately the old, forceful call: this flag exists to
                // test a focus guard against an app that steals the front.
                NSApp.activate(ignoringOtherApps: true)
            }
        }
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ app: NSApplication) -> Bool { true }

    func buildMenu() {
        let main = NSMenu()
        let appItem = NSMenuItem(title: "Baaz Fixture", action: nil, keyEquivalent: "")
        let appMenu = NSMenu(title: "Baaz Fixture")
        appMenu.addItem(withTitle: "Quit Baaz Fixture", action: #selector(NSApplication.terminate(_:)), keyEquivalent: "q")
        appItem.submenu = appMenu
        main.addItem(appItem)

        let colourItem = NSMenuItem(title: "Colour", action: nil, keyEquivalent: "")
        let colourMenu = NSMenu(title: "Colour")
        for name in ["Red", "Green", "Blue"] {
            let item = colourMenu.addItem(withTitle: name, action: #selector(colourFromMenu(_:)), keyEquivalent: "")
            item.target = self
        }
        colourItem.submenu = colourMenu
        main.addItem(colourItem)
        NSApp.mainMenu = main
    }

    func buildWindow() {
        window = NSWindow(
            contentRect: NSRect(x: 200, y: 200, width: 420, height: 560),
            styleMask: [.titled, .closable, .miniaturizable, .resizable],
            backing: .buffered,
            defer: false)
        window.title = "Baaz Fixture"
        window.isReleasedWhenClosed = false

        increment.target = self
        increment.action = #selector(incrementClicked)
        increment.setAccessibilityLabel("Increment")
        countLabel.setAccessibilityLabel("Count")

        nameField.placeholderString = "Name"
        nameField.setAccessibilityLabel("Name")
        nameField.target = self
        nameField.action = #selector(changed)
        helloLabel.setAccessibilityLabel("Hello")

        enabled.target = self
        enabled.action = #selector(changed)
        enabled.setAccessibilityLabel("Enabled")

        colour.addItems(withTitles: ["Red", "Green", "Blue"])
        colour.target = self
        colour.action = #selector(changed)
        colour.setAccessibilityLabel("Colour")

        deleteAll.target = self
        deleteAll.action = #selector(deleteClicked)
        deleteAll.setAccessibilityLabel("Delete all")

        password.placeholderString = "Password"
        password.setAccessibilityLabel("Password")
        password.target = self
        password.action = #selector(changed)

        let column = NSTableColumn(identifier: NSUserInterfaceItemIdentifier("row"))
        column.title = "Row"
        column.width = 360
        table.addTableColumn(column)
        table.dataSource = self
        table.setAccessibilityLabel("Rows")
        let scroll = NSScrollView()
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        scroll.translatesAutoresizingMaskIntoConstraints = false
        scroll.heightAnchor.constraint(equalToConstant: 240).isActive = true

        let stack = NSStackView(views: [
            increment, countLabel, nameField, helloLabel, enabled, colour, deleteAll, password, scroll,
        ])
        stack.orientation = .vertical
        stack.alignment = .leading
        stack.spacing = 10
        stack.edgeInsets = NSEdgeInsets(top: 16, left: 16, bottom: 16, right: 16)
        stack.translatesAutoresizingMaskIntoConstraints = false
        let content = NSView()
        content.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: content.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: content.trailingAnchor),
            stack.topAnchor.constraint(equalTo: content.topAnchor),
            nameField.widthAnchor.constraint(equalToConstant: 240),
            password.widthAnchor.constraint(equalToConstant: 240),
            scroll.widthAnchor.constraint(equalTo: stack.widthAnchor, constant: -32),
        ])
        window.contentView = content
    }

    // MARK: actions

    @objc func incrementClicked() {
        count += 1
        refresh()
    }

    @objc func changed() { refresh() }

    @objc func colourFromMenu(_ item: NSMenuItem) {
        colour.selectItem(withTitle: item.title)
        refresh()
    }

    @objc func deleteClicked() {
        alerts += 1
        refresh()
        if selfTest {
            // No sheet without a window on screen: the self-test answers yes.
            confirmDeleted(true)
            return
        }
        let alert = NSAlert()
        alert.messageText = "Delete everything?"
        alert.addButton(withTitle: "Delete")
        alert.addButton(withTitle: "Cancel")
        alert.beginSheetModal(for: window) { [weak self] response in
            self?.confirmDeleted(response == .alertFirstButtonReturn)
        }
    }

    func confirmDeleted(_ yes: Bool) {
        if yes { deleted = true }
        refresh()
    }

    // MARK: table

    func numberOfRows(in tableView: NSTableView) -> Int { 200 }

    func tableView(_ tableView: NSTableView, objectValueFor column: NSTableColumn?, row: Int) -> Any? {
        "Row \(row + 1)"
    }

    // MARK: state

    /// The state as JSON with sorted keys, read from the controls themselves.
    func stateJSON() -> String {
        let state: [String: Any] = [
            "count": count,
            "name": nameField.stringValue,
            "enabled": enabled.state == .on,
            "colour": colour.titleOfSelectedItem ?? "",
            "deleted": deleted,
            "alerts": alerts,
            "password_len": password.stringValue.count,
        ]
        let data = try! JSONSerialization.data(withJSONObject: state, options: [.sortedKeys])
        return String(data: data, encoding: .utf8)!
    }

    /// Updates the derived labels and writes the state file when it changed.
    func refresh() {
        countLabel.stringValue = "Count: \(count)"
        helloLabel.stringValue = "Hello, \(nameField.stringValue)"
        let json = stateJSON()
        guard json != lastWritten, let path = statePath else { return }
        let tmp = path + ".tmp"
        do {
            try json.write(toFile: tmp, atomically: false, encoding: .utf8)
            _ = try FileManager.default.replaceItemAt(URL(fileURLWithPath: path), withItemAt: URL(fileURLWithPath: tmp))
            lastWritten = json
        } catch {
            FileHandle.standardError.write("fixture: cannot write \(path): \(error)\n".data(using: .utf8)!)
        }
    }

    // MARK: self-test

    /// Clicks each control in-process, then checks the labels and the state
    /// file. Exits the process.
    func runSelfTest() -> Never {
        increment.performClick(nil)
        increment.performClick(nil)
        increment.performClick(nil)
        nameField.stringValue = "Baaz"
        nameField.sendAction(nameField.action, to: nameField.target)
        enabled.performClick(nil)
        colour.selectItem(withTitle: "Green")
        colour.sendAction(colour.action, to: colour.target)
        let blue = NSApp.mainMenu?.item(withTitle: "Colour")?.submenu?.item(withTitle: "Blue")
        if let blue { colourFromMenu(blue) }
        deleteAll.performClick(nil)
        password.stringValue = "abcd"
        password.sendAction(password.action, to: password.target)

        var problems: [String] = []
        if countLabel.stringValue != "Count: 3" { problems.append("count label \(countLabel.stringValue)") }
        if helloLabel.stringValue != "Hello, Baaz" { problems.append("hello label \(helloLabel.stringValue)") }
        if blue == nil { problems.append("no Colour > Blue menu item") }
        let want = #"{"alerts":1,"colour":"Blue","count":3,"deleted":true,"enabled":true,"name":"Baaz","password_len":4}"#
        if let path = statePath {
            let got = (try? String(contentsOfFile: path, encoding: .utf8)) ?? "<unreadable>"
            if got != want { problems.append("state file \(got), want \(want)") }
        } else {
            problems.append("no --state path")
        }
        if NSApp.isActive { problems.append("the fixture activated itself") }
        for p in problems { print("self-test: \(p)") }
        print(problems.isEmpty ? "self-test: ok" : "self-test: FAILED")
        exit(problems.isEmpty ? 0 : 1)
    }
}

@main
enum Main {
    static func main() {
        var statePath = ProcessInfo.processInfo.environment["FIXTURE_STATE"]
        var selfTest = false
        var selfActivate: Double?
        var args = CommandLine.arguments.dropFirst().makeIterator()
        while let arg = args.next() {
            switch arg {
            case "--state": statePath = args.next()
            case "--self-test": selfTest = true
            case "--self-activate": selfActivate = args.next().flatMap(Double.init)
            default:
                // Launch Services may add its own arguments (-psn_…); ignore them.
                continue
            }
        }
        let app = NSApplication.shared
        let fixture = Fixture(statePath: statePath, selfTest: selfTest, selfActivate: selfActivate)
        app.delegate = fixture
        app.setActivationPolicy(selfTest ? .accessory : .regular)
        if selfTest {
            // Build everything without running the event loop: nothing is
            // shown and nothing can bring the app forward.
            fixture.buildMenu()
            fixture.buildWindow()
            fixture.refresh()
            fixture.runSelfTest()
        }
        app.run()
    }
}
