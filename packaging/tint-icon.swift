// Draws every size of an icon in another color. Usage: swift tint-icon.swift ICONSET DEGREES
import CoreImage
import Foundation

let folder = URL(filePath: CommandLine.arguments[1])
let angle = Double(CommandLine.arguments[2])! * .pi / 180
let context = CIContext()
let space = CGColorSpace(name: CGColorSpace.sRGB)!
for file in try FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil) {
    let image = CIImage(contentsOf: file)!.applyingFilter("CIHueAdjust", parameters: [kCIInputAngleKey: angle])
    try context.writePNGRepresentation(of: image, to: file, format: .RGBA8, colorSpace: space)
}
