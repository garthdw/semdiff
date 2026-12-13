package checkout

import "example.com/shop/cart"

func Receipt(c *cart.Cart) string {
	return cart.FormatPrice(c.Total())
}

func Sum(item cart.Priced) float64 {
	return item.Total()
}
