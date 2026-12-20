struct Discount {
    let percent: Int

    func apply(to price: Int) -> Int {
        price - price * percent / 100
    }

    static func best(
        of discounts: [Discount],
        for price: Int
    ) -> Discount? {
        discounts.min(by: {
            $0.apply(to: price) < $1.apply(to: price)
        })
    }
}
