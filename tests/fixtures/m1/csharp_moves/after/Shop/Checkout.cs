namespace Shop;

public class Checkout
{
    public void Pay(Cart cart)
    {
        gateway.Charge(cart.Total() + Shipping(cart) + Tax(cart));
    }

    public decimal Shipping(Cart cart)
    {
        return cart.Total() > 50 ? 0 : 5;
    }
}

public class Taxes
{
    private const decimal Rate = 0.2m;

    public decimal Tax(Cart cart)
    {
        return cart.Total() * 0.2m;
    }
}
