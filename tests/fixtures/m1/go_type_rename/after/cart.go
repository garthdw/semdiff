package cart

type Basket struct {
	items []string
}

func (c *Basket) Add(item string) {
	c.items = append(c.items, item)
}

func (c Basket) Len() int {
	return len(c.items)
}
