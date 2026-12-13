package p

type (
	Cart struct {
		Items []*Item
		Total int64
	}
	Item struct {
		Price int64
	}
)
