package cart

import (
	"fmt"
	"strings"
)

const (
	MaxItems = 100
	TaxRate  = 0.25
)

var ErrEmpty = fmt.Errorf("empty cart")

// Item is something you can buy.
type Item struct {
	Name     string
	Price    float64
	Quantity int
}

type Priced interface {
	Total() float64
	Label() string
}

type Cart[T any] struct {
	items []Item
	extra T
}

// Add puts an item in the cart.
func (c *Cart[T]) Add(item Item) {
	if item.Quantity == 0 {
		item.Quantity = 1
	}
	c.items = append(c.items, item)
}

func (c Cart[T]) Total() float64 {
	total := 0.0
	for _, item := range c.items {
		total += item.Price * float64(item.Quantity)
	}
	return total
}

func Describe(c *Cart[int]) string {
	names := []string{}
	for _, item := range c.items {
		names = append(names, item.Name)
	}
	return strings.Join(names, ", ")
}
