namespace Shop;

public class Cart
{
    public void Add(Item item)
    {
        items.Add(item);
    }

    public void Add(Item item, int count)
    {
        items.AddRange(Enumerable.Repeat(item, count));
    }

    public void Add(string name)
    {
        Add(catalogue.Find(name));
    }

    public static bool operator ==(Cart left, Cart right) => left.Equals(right);

    public static bool operator !=(Cart left, Cart right) => left.Equals(right);

    public Item this[int index] => items[index];
}
