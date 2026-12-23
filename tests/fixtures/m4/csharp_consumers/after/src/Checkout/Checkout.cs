using Shop;
using Shop.Pricing;

namespace Checkout
{
    public class Till
    {
        public string Receipt(Cart cart)
        {
            cart.Add(1);
            return Money.Format(cart.Total());
        }

        public string Export(Cart cart) => Money.Format(cart.Total(), "USD");

        public decimal Sum(IPriced item) => item.Total();
    }
}
