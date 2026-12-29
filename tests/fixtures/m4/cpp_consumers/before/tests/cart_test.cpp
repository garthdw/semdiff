#include <gtest/gtest.h>

#include "../src/shop/cart.h"

TEST(CartTest, Formats) {
    EXPECT_EQ(shop::format(1), "€1");
}
