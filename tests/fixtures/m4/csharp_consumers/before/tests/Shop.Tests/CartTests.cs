using Shop;
using Shop.Pricing;
using Xunit;

public class CartTests
{
    [Fact]
    public void Formats()
    {
        Assert.Equal("€1", Money.Format(1));
    }
}
