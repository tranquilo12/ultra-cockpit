// swift-tools-version: 6.2
import PackageDescription

let package = Package(
    name: "UltraCockpit",
    platforms: [
        .macOS(.v26)
    ],
    products: [
        .library(name: "UltraCockpitCore", targets: ["UltraCockpitCore"]),
        .executable(name: "UltraCockpit", targets: ["UltraCockpit"])
    ],
    targets: [
        .target(
            name: "CUltraShm",
            path: "Sources/CUltraShm",
            publicHeadersPath: "include"
        ),
        .target(
            name: "UltraCockpitCore",
            dependencies: ["CUltraShm"],
            path: "Sources/UltraCockpitCore",
            swiftSettings: [
                .swiftLanguageMode(.v5)
            ]
        ),
        .executableTarget(
            name: "UltraCockpit",
            dependencies: ["UltraCockpitCore"],
            path: "Sources/UltraCockpit",
            resources: [.copy("Fonts")],
            swiftSettings: [
                .swiftLanguageMode(.v5)
            ],
            linkerSettings: [
                .linkedFramework("AppKit"),
                .linkedFramework("SwiftUI"),
                .linkedFramework("Foundation"),
                .linkedFramework("LocalAuthentication")
            ]
        ),
        .testTarget(
            name: "UltraCockpitCoreTests",
            dependencies: ["UltraCockpitCore"],
            path: "Tests/UltraCockpitCoreTests",
            swiftSettings: [
                .swiftLanguageMode(.v5)
            ]
        ),
        // Draws the real HUD and Control Centre offscreen. Writes PNGs only on request.
        .testTarget(
            name: "UltraCockpitRenderTests",
            dependencies: ["UltraCockpit", "UltraCockpitCore", "CUltraShm"],
            path: "Tests/UltraCockpitRenderTests",
            swiftSettings: [
                .swiftLanguageMode(.v5)
            ]
        )
    ]
)
