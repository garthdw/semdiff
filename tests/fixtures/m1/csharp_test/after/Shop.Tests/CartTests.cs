using Xunit;

namespace Shop.Tests;

public class CartTests
{
    [Fact(DisplayName = "starts empty")]
    public void StartsEmpty()
    {
        Assert.Empty(new Cart("Ada").Items);
    }

    [Theory]
    [InlineData(1)]
    [InlineData(2)]
    [InlineData(30)]
    public void AddsItems(int count)
    {
        var cart = Filled(count);
        Assert.Equal(count, cart.Count);
    }

    private static Cart Filled(int count)
    {
        var cart = new Cart("Ada");
        cart.Add(new Item("Tea", 3), count);
        return cart;
    }
}
