import CoreGraphics
import Foundation
import Testing

@testable import HanabottiCore

private func screen(_ id: String, _ x: CGFloat, _ y: CGFloat, _ width: CGFloat, _ height: CGFloat) -> ScreenArea {
    let frame = CGRect(x: x, y: y, width: width, height: height)
    return ScreenArea(id: id, frame: frame, visible: CGRect(x: x, y: y, width: width, height: height - 30))
}

private let laptop = screen("laptop", 0, 0, 1500, 980)
private let wide = screen("wide", 1500, 0, 2560, 1440)

@Test func windowGoesBackToItsDisplay() throws {
    let frame = CGRect(x: 1600, y: 700, width: 900, height: 600)
    let place = try #require(WindowPlace(frame: frame, on: [laptop, wide]))
    #expect(place.screen == "wide")
    #expect(place.frame(on: [laptop, wide]) == frame)
    #expect(place.frame(on: [wide, laptop]) == frame)
    // The display now stands on the other side.
    let left = screen("wide", -2560, 0, 2560, 1440)
    #expect(place.frame(on: [laptop, left]) == frame.offsetBy(dx: -4060, dy: 0))
}

@Test func windowOfAMissingDisplayIsWhollyInSight() throws {
    let place = try #require(WindowPlace(frame: wide.visible, on: [laptop, wide]))
    #expect(place.frame(on: [laptop]) == laptop.visible)
    let small = try #require(WindowPlace(frame: CGRect(x: 3000, y: 900, width: 800, height: 500), on: [laptop, wide]))
    let there = try #require(small.frame(on: [laptop]))
    #expect(laptop.visible.contains(there) && there.size == CGSize(width: 800, height: 500))
    #expect(small.frame(on: []) == nil)
}

@Test func windowFitsADisplayThatHasBecomeSmaller() throws {
    let place = try #require(WindowPlace(frame: wide.visible, on: [laptop, wide]))
    let smaller = screen("wide", 1500, 0, 1280, 720)
    #expect(place.frame(on: [laptop, smaller]) == smaller.visible)
}

/// The user may leave a part of a window out of sight.
@Test func windowMayHangOverTheEdge() throws {
    let frame = CGRect(x: -300, y: 100, width: 900, height: 600)
    #expect(try #require(WindowPlace(frame: frame, on: [laptop])).frame(on: [laptop]) == frame)
    #expect(WindowPlace(frame: CGRect(x: -20000, y: 0, width: 900, height: 600), on: [laptop]) == nil)
}
