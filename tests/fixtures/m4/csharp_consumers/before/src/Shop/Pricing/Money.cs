namespace Shop.Pricing;

public interface IPriced
{
    decimal Total();
}

public static class Money
{
    public static string Format(decimal amount)
    {
        return "EUR " + amount;
    }

    public static string Format(decimal amount, string currency) => currency + " " + amount;
}
