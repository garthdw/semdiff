public protocol Priced {
    func total() -> Double
}

public func formatPrice(_ amount: Double) -> String {
    "EUR " + String(amount)
}

public final class Cart: Priced {
    var prices: [Double] = []

    public init() {}

    public func add(price: Double, count: Int = 1) {
        prices.append(price * Double(count))
    }

    public func total() -> Double {
        var running = 0.0
        for price in prices {
            running += price * 1.2
        }
        return running
    }

    public func label() -> String {
        formatPrice(total())
    }
}
