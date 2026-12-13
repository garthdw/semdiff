package shapes

type Circle struct {
	Radius float64
}

type Square struct {
	Side float64
}

func (s *Square) Scale(factor float64) {
	s.Side *= factor
	s.Side += 1
}

func (s *Square) Area() float64 {
	return s.Side * s.Side
}
