import Testing
import XCTest
@testable import Shop

final class CartTests: XCTestCase {
    func testAddAppendsItem() {
        let cart = Cart()
        cart.add(item: makeItem(), quantity: 2)
        XCTAssertEqual(cart.items.count, 2)
    }

    func makeItem() -> Item {
        Item(name: "Tea", price: 3)
    }
}

@Test("the total sums every price")
func totalSumsPrices() {
    let cart = Cart(items: [Item(name: "Tea", price: 3), Item(name: "Jam", price: 4)])
    #expect(cart.total == 7)
}
