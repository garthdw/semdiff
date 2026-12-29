#include "cart.h"

#include <numeric>

namespace shop {

Cart::Cart(std::string owner) : owner_(std::move(owner)) {}

void Cart::add(const Item& item) {
    items_.push_back(item);
}

int Cart::total() const {
    int sum = 0;
    for (const auto& item : items_) {
        sum += item.price;
    }
    return sum;
}

std::string Cart::describe() const {
    const auto sum = total();
    return owner_ + " pays " + std::to_string(sum);
}

}  // namespace shop
