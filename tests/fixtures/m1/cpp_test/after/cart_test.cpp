#include <gtest/gtest.h>

TEST(CartTest, StartsEmpty) {
    Cart cart("Ada");
    EXPECT_TRUE(cart.empty());
    EXPECT_EQ(cart.total(), 0);
}

TEST(CartTest, HasAnOwner) {
    EXPECT_EQ(Cart("Ada").owner(), "Ada");
}

TEST_CASE("adds items", "[cart]") {
    Cart cart("Ada");
    SECTION("once") {
        cart.add(tea);
        REQUIRE(cart.total() == 4);
    }
}
