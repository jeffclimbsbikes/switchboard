// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "Switchboard",
    platforms: [.macOS(.v14)],
    targets: [
        .target(name: "SwitchboardKit"),
        .executableTarget(name: "Switchboard", dependencies: ["SwitchboardKit"]),
        .executableTarget(name: "switchboard-engine"),
        .testTarget(name: "SwitchboardKitTests", dependencies: ["SwitchboardKit", "switchboard-engine"]),
    ]
)
