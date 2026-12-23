namespace Shop;

public partial class Cart
{
    public decimal Total()
    {
        var running = 0m;
        foreach (var price in prices)
        {
            running += price * 1.2m;
        }
        return running;
    }
}
