// swift-tools-version:6.0
import PackageDescription

let package = Package(
    name: "AppleFmShim",
    platforms: [.macOS(.v14)],
    products: [
        .library(name: "AppleFmShim", type: .static, targets: ["AppleFmShim"]),
    ],
    targets: [
        .target(
            name: "AppleFmShim",
            swiftSettings: [.swiftLanguageMode(.v5)]
        ),
        .testTarget(
            name: "AppleFmShimTests",
            dependencies: ["AppleFmShim"],
            exclude: ["Fixtures"],
            swiftSettings: [.swiftLanguageMode(.v5)]
        ),
    ]
)
