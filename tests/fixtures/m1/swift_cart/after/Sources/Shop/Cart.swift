import Foundation

/// The items a customer is about to buy.
final class Cart {
    private(set) var items: [Item] = []

    var total: Int {
        items.reduce(0) { $0 + $1.price * $1.quantity }
    }

    init(items: [Item] = []) {
        self.items = items
    }

    func add(item: Item, quantity: Int = 1) {
        for _ in 0..<quantity {
            items.append(item)
        }
    }

    func removeAll() {
        items.removeAll()
    }
}

struct Item: Equatable {
    let name: String
    let price: Int
    var quantity = 1
}
