import Foundation
import ServiceManagement

public enum Registration: Equatable, Sendable { case off, on, needsApproval }

@MainActor
public protocol BackgroundItem: AnyObject {
    var registration: Registration { get }
    /// Whether launchd has it. An upgrade by Homebrew takes it out of launchd while macOS still counts it as on.
    var isLoaded: Bool { get async }
    func register() throws
    func unregister() async throws
}

public final class ServiceItem: BackgroundItem {
    private let service: SMAppService
    private let label: String?

    public static func engine() -> ServiceItem {
        let label = "io.github.jeffclimbsbikes.switchboard.engine"
        return ServiceItem(.agent(plistName: "\(label).plist"), label: label)
    }

    public static func menuBarApp() -> ServiceItem { ServiceItem(.mainApp, label: nil) }

    private init(_ service: SMAppService, label: String?) { (self.service, self.label) = (service, label) }

    public var isLoaded: Bool {
        get async {
            guard let label else { return registration == .on }
            return await withCheckedContinuation { continuation in
                let launchctl = Process()
                launchctl.executableURL = URL(filePath: "/bin/launchctl")
                launchctl.arguments = ["print", "gui/\(getuid())/\(label)"]
                launchctl.standardOutput = FileHandle.nullDevice
                launchctl.standardError = FileHandle.nullDevice
                launchctl.terminationHandler = { continuation.resume(returning: $0.terminationStatus == 0) }
                do { try launchctl.run() } catch {
                    launchctl.terminationHandler = nil
                    continuation.resume(returning: true)
                }
            }
        }
    }

    public var registration: Registration {
        switch service.status {
        case .enabled: .on
        case .requiresApproval: .needsApproval
        default: .off
        }
    }

    public func register() throws { try service.register() }

    public func unregister() async throws { try await service.unregister() }
}
