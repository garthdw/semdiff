import Testing
import XCTest
@testable import Shop

final class CartTests: XCTestCase {
    func testFormatPrice() {
        XCTAssertEqual(formatPrice(1), "€1.0")
    }
}

@Test func formatsTwo() {
    #expect(formatPrice(2) == "€2.0")
}
