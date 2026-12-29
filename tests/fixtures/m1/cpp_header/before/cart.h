#ifndef SHOP_CART_H
#define SHOP_CART_H

#include <string>
#include <vector>

#define SHOP_MAX_ITEMS 10

namespace shop {

class Item;

/// The items a customer is about to buy.
template <typename T>
class Cart {
public:
    explicit Cart(std::string owner);
    void add(const T& item);
    int total() const;

private:
    std::string owner_;
    std::vector<T> items_;
};

enum class Size { Small, Large };

int count(const Cart<Item>& cart);

}  // namespace shop

#endif  // SHOP_CART_H
