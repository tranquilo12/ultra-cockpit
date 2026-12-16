import AppKit
import Foundation
import UltraCockpitCore

enum LaunchAgentController {
    static let daemonLabel = "local.ultra-cockpit.daemon"
    static let menubarLabel = "local.ultra-cockpit.menubar"

    static var daemonPlistPath: String {
        "\(NSHomeDirectory())/Library/LaunchAgents/\(daemonLabel).plist"
    }

    static var daemonStdoutLogPath: String {
        "\(UnixIpcPaths.defaultStateDir)/daemon.stdout.log"
    }

    static var daemonStderrLogPath: String {
        "\(UnixIpcPaths.defaultStateDir)/daemon.stderr.log"
    }

    @discardableResult
    static func startDaemon() -> (ok: Bool, message: String) {
        let uid = getuid()
        let serviceTarget = "gui/\(uid)/\(daemonLabel)"
        if runLaunchctl(["print", serviceTarget]) == 0 {
            let rc = runLaunchctl(["kickstart", serviceTarget])
            return rc == 0
                ? (true, "Started \(daemonLabel)")
                : (false, "launchctl kickstart failed (\(rc))")
        }
        guard FileManager.default.fileExists(atPath: daemonPlistPath) else {
            return (false, "LaunchAgent not installed — run apps/UltraCockpit/build_app.sh")
        }
        let bootRc = runLaunchctl(["bootstrap", "gui/\(uid)", daemonPlistPath])
        let kickRc = runLaunchctl(["kickstart", serviceTarget])
        if bootRc == 0 || kickRc == 0 {
            return (true, "Bootstrapped & started \(daemonLabel)")
        }
        return (false, "Failed to start \(daemonLabel) (bootstrap \(bootRc), kickstart \(kickRc))")
    }

    @discardableResult
    static func restartDaemon() -> (ok: Bool, message: String) {
        let uid = getuid()
        let serviceTarget = "gui/\(uid)/\(daemonLabel)"
        if runLaunchctl(["print", serviceTarget]) != 0 {
            return startDaemon()
        }
        let rc = runLaunchctl(["kickstart", "-k", serviceTarget])
        return rc == 0
            ? (true, "Restarted \(daemonLabel)")
            : (false, "launchctl kickstart -k failed (\(rc))")
    }

    @MainActor
    static func openDaemonLog() -> Bool {
        let candidates = [daemonStderrLogPath, daemonStdoutLogPath]
        guard let path = candidates.first(where: { FileManager.default.fileExists(atPath: $0) }) else {
            return false
        }
        let url = URL(fileURLWithPath: path)
        if let consoleUrl = NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.apple.Console") {
            NSWorkspace.shared.open([url], withApplicationAt: consoleUrl, configuration: NSWorkspace.OpenConfiguration())
        } else {
            NSWorkspace.shared.open(url)
        }
        return true
    }

    private static func runLaunchctl(_ args: [String]) -> Int32 {
        let proc = Process()
        proc.executableURL = URL(fileURLWithPath: "/bin/launchctl")
        proc.arguments = args
        proc.standardOutput = FileHandle.nullDevice
        proc.standardError = FileHandle.nullDevice
        do {
            try proc.run()
            proc.waitUntilExit()
            return proc.terminationStatus
        } catch {
            return -1
        }
    }
}
