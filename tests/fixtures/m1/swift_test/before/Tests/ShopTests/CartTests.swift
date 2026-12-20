import Testing
import XCTest
@testable import Shop

final class CartTests: XCTestCase {
    func testAddAppendsItem() {
        let cart = Cart()
        cart.add(item: Item(name: "Tea", price: 3))
        XCTAssertEqual(cart.items.count, 1)
    }

    func makeItem() -> Item {
        Item(name: "Tea", price: 3)
    }
}

@Test func totalSumsPrices() {
    let cart = Cart(items: [Item(name: "Tea", price: 3)])
    #expect(cart.total == 3)
}
