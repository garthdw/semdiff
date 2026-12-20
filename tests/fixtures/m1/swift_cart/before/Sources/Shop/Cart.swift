import Foundation

/// The items a customer is about to buy.
final class Cart {
    private(set) var items: [Item] = []

    var total: Int {
        items.reduce(0) { $0 + $1.price }
    }

    init(items: [Item] = []) {
        self.items = items
    }

    func add(item: Item) {
        items.append(item)
    }

    func clear() {
        items.removeAll()
    }
}

struct Item: Equatable {
    let name: String
    let price: Int
}
