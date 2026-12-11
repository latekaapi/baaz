// winhelp: the live runner's window and screen facts (docs/95-testing.md §2).
//   winhelp winid <pid>    the largest on-screen layer-0 window of that pid (0 = none)
//   winhelp panels <pid>   ids of that pid's on-screen windows above layer 0 (menus, popovers)
//   winhelp locked         1 when the session's screen is locked, else 0
//   winhelp park           move the pointer below and right of the 1440x900 capture area
// Reads window lists only; `park` is the one action and it moves the pointer, nothing else.
import CoreGraphics
import Foundation

let args = CommandLine.arguments
func windows(_ pid: Int32) -> [[String: Any]] {
    let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly], kCGNullWindowID) as? [[String: Any]] ?? []
    return list.filter { ($0[kCGWindowOwnerPID as String] as? Int32) == pid }
}
switch args.count > 1 ? args[1] : "" {
case "winid":
    var best: (Int, Double) = (0, 0)
    for w in windows(Int32(args[2]) ?? 0) where (w[kCGWindowLayer as String] as? Int) == 0 {
        let b = w[kCGWindowBounds as String] as? [String: Double] ?? [:]
        let area = (b["Width"] ?? 0) * (b["Height"] ?? 0)
        if area > best.1 { best = (w[kCGWindowNumber as String] as? Int ?? 0, area) }
    }
    print(best.0)
case "panels":
    let ids = windows(Int32(args[2]) ?? 0)
        .filter { ($0[kCGWindowLayer as String] as? Int ?? 0) > 0 }
        .compactMap { $0[kCGWindowNumber as String] as? Int }
    print(ids.map(String.init).joined(separator: " "))
case "locked":
    let d = CGSessionCopyCurrentDictionary() as? [String: Any] ?? [:]
    print((d["CGSSessionScreenIsLocked"] as? Bool ?? false) ? 1 : 0)
case "park":
    CGWarpMouseCursorPosition(CGPoint(x: 1700, y: 1000))
    print("parked")
default:
    FileHandle.standardError.write("usage: winhelp winid|panels <pid> | locked | park\n".data(using: .utf8)!)
    exit(2)
}
