// swift-tools-version: 6.0
import Foundation
import PackageDescription

// Local ad-hoc builds cannot load an embedded framework under library validation.
let updates = ProcessInfo.processInfo.environment["HANDY_ENABLE_UPDATES"] == "1"

let package = Package(
    name: "HandyUI",
    platforms: [
        .macOS(.v15)
    ],
    products: [
        .executable(name: "HandyUI", targets: ["HandyUI"])
    ],
    dependencies: updates ? [
        .package(url: "https://github.com/sparkle-project/Sparkle", exact: "2.11.1")
    ] : [],
    targets: [
        .executableTarget(
            name: "HandyUI",
            dependencies: updates ? [.product(name: "Sparkle", package: "Sparkle")] : [],
            path: "Sources/HandyUI",
            swiftSettings: [
                .swiftLanguageMode(.v6)
            ] + (updates ? [.define("HANDY_UPDATES")] : [])
        ),
        .testTarget(
            name: "HandyUITests",
            dependencies: ["HandyUI"],
            path: "Tests/HandyUITests",
            swiftSettings: [
                .swiftLanguageMode(.v6)
            ]
        )
    ]
)
