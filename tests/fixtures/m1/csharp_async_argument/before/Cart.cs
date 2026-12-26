namespace Shop;

public class Cart
{
    private readonly List<Item> items = [];

    public Task Save(bool async)
    {
        return Store(items, async);
    }

    public decimal Total() => items.Sum(item => item.Price);
}
