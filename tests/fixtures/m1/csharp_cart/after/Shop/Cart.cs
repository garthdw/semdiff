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

        public int Count => items.Count;

        public void Add(Item item, int quantity = 1)
        {
            for (var added = 0; added < quantity; added++)
            {
                items.Add(item);
            }
        }

        public decimal Total()
        {
            return items.Sum(item => item.Price);
        }

        public string Summary()
        {
            var total = Total();
            return $"{Owner} pays {total:F0}";
        }
    }

    public record Item(string Name, decimal Price, string? Note = null);
}
