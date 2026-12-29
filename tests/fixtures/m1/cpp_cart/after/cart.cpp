#include "cart.h"

#include <algorithm>
#include <numeric>

namespace shop {

Cart::Cart(std::string owner) : owner_(std::move(owner)) {}

void Cart::add(const Item& item, int quantity) {
    for (int added = 0; added < quantity; ++added) {
        items_.push_back(item);
    }
}

int Cart::total() const {
    int sum = 0;
    for (const auto& item : items_) {
        sum += item.price * item.quantity;
    }
    return sum;
}

std::string Cart::summary() const {
    const auto sum = total();
    return owner_ + " pays " + std::to_string(sum);
}

bool Cart::empty() const {
    return items_.empty();
}

}  // namespace shop
