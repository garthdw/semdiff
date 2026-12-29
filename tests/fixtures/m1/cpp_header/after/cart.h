#ifndef SHOP_CART_H
#define SHOP_CART_H

#include <memory>
#include <string>
#include <vector>

#define SHOP_MAX_ITEMS 20

namespace shop {

class Item;

/// The items a customer is about to buy.
template <typename T>
class Cart {
public:
    explicit Cart(std::string owner);
    void add(const T& item, int quantity = 1);
    int total() const;
    bool empty() const { return items_.empty(); }

private:
    std::string owner_;
    std::vector<std::unique_ptr<T>> items_;
};

enum class Size { Small, Medium, Large };

int count(const Cart<Item>& cart);

}  // namespace shop

#endif  // SHOP_CART_H
