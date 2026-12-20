extension Cart {
    var isEmpty: Bool {
        items.isEmpty
    }
}

extension Cart: CustomStringConvertible, Sendable {
    var description: String {
        "Cart(\(items.count) items, \(formattedTotal()))"
    }

    func formattedTotal() -> String {
        "$\(total)"
    }
}

extension Cart {
    static let empty = Cart()
}
