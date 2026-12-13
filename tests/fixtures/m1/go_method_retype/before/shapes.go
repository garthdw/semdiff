package shapes

type Circle struct {
	Radius float64
}

type Square struct {
	Side float64
}

func (c *Circle) Scale(factor float64) {
	c.Radius *= factor
	c.Radius += 1
}

func (s *Square) Area() float64 {
	return s.Side * s.Side
}
