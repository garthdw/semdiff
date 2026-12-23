using Xunit;

namespace Shop.Tests;

public class CartTests
{
    [Fact]
    public void StartsEmpty()
    {
        Assert.Empty(new Cart("Ada").Items);
    }

    [Theory]
    [InlineData(1)]
    [InlineData(2)]
    public void AddsItems(int count)
    {
        var cart = Filled(count);
        Assert.Equal(count, cart.Count);
    }

    private static Cart Filled(int count)
    {
        return new Cart("Ada");
    }
}
