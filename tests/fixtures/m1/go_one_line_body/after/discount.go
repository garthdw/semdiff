package discount

type Discount struct{ Percent int }

func (d Discount) Apply(price int) int {
	return price - price*d.Percent/100
}

var codes = map[string]int{
	"spring": 10,
	"summer": 15,
}
