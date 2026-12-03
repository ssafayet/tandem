// swift-tools-version:5.10
import PackageDescription
import Foundation

// Embed Info.plist (usage descriptions, bundle id) into the helper binary itself.
let supportDir = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("Support")

let package = Package(
    name: "TandemCapture",
    platforms: [.macOS(.v14)],
    products: [.executable(name: "tandem-capture", targets: ["TandemCapture"])],
    targets: [
        .executableTarget(
            name: "TandemCapture",
            path: "Sources/TandemCapture",
            swiftSettings: [.unsafeFlags(["-warnings-as-errors"], .when(configuration: .release))],
            linkerSettings: [
                .unsafeFlags([
                    "-Xlinker", "-sectcreate", "-Xlinker", "__TEXT", "-Xlinker", "__info_plist",
                    "-Xlinker", supportDir.appendingPathComponent("Info.plist").path,
                ]),
            ]
        ),
    ],
    swiftLanguageVersions: [.v5]
)
