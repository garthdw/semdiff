using System.Collections.Generic;
using System.Linq;

namespace Shop
{
    /// <summary>The items a customer is about to buy.</summary>
    public class Cart
    {
        private readonly List<Item> items = new();

        public Cart(string owner)
        {
            Owner = owner;
        }

        public string Owner { get; }

        public void Add(Item item)
        {
            items.Add(item);
        }

        public decimal Total()
        {
            return items.Sum(item => item.Price);
        }

        public string Describe()
        {
            var total = Total();
            return $"{Owner} pays {total:F2}";
        }
    }

    public record Item(string Name, decimal Price);
}
