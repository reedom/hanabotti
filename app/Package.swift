// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "Hanabotti",
    platforms: [.macOS(.v15)],
    targets: [
        .target(name: "HanabottiCore"),
        .executableTarget(name: "Hanabotti", dependencies: ["HanabottiCore"]),
        .testTarget(name: "HanabottiCoreTests", dependencies: ["HanabottiCore"]),
        .testTarget(name: "HanabottiTests", dependencies: ["Hanabotti"]),
    ]
)
