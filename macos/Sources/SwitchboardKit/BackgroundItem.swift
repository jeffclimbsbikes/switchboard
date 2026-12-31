import ServiceManagement

public enum Registration: Equatable, Sendable { case off, on, needsApproval }

@MainActor
public protocol BackgroundItem: AnyObject {
    var registration: Registration { get }
    func register() throws
    func unregister() async throws
}

public final class ServiceItem: BackgroundItem {
    private let service: SMAppService

    public static func engine() -> ServiceItem {
        ServiceItem(.agent(plistName: "io.github.jeffclimbsbikes.switchboard.engine.plist"))
    }

    public static func menuBarApp() -> ServiceItem { ServiceItem(.mainApp) }

    private init(_ service: SMAppService) { self.service = service }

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
