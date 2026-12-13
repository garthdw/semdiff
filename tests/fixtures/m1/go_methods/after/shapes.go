package shapes

type Circle struct {
	Radius float64
}

type Square struct {
	Side float64
}

func (c Circle) Area() float64 {
	return 3.14 * c.Radius * c.Radius
}

func (s *Square) Describe() string {
	return "square"
}

func (s Square) Area() float64 {
	return s.Side * s.Side
}

func (c *Circle) Grow(by float64) {
	c.Radius += by
}
