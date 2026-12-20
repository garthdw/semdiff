struct Stock {
    var counts: [String: Int] = [:]

    func count(of name: String) -> Int {
        counts[name, default: 0]
    }

    mutating func reserve(_ name: String {
        counts[name, default: 0] -= 1
    }

    func isAvailable(_ name: String) -> Bool {
        count(of: name) > 0
    }
}
