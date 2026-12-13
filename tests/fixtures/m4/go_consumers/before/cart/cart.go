package cart

import "fmt"

type Priced interface {
	Total() float64
}

type Cart struct {
	prices []float64
}

func FormatPrice(amount float64) string {
	return fmt.Sprintf("€%.2f", amount)
}

func (c *Cart) Add(price float64) {
	c.prices = append(c.prices, price)
}

func (c *Cart) Total() float64 {
	total := 0.0
	for _, price := range c.prices {
		total += price
	}
	return total
}

func (c *Cart) Label() string {
	return FormatPrice(c.Total())
}

func Unused() {}
