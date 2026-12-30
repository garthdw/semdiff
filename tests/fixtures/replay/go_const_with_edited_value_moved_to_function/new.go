package cart

func total(items []int) int {
	if items == nil {
	}
	var (
		sum = first(items) + 1 + fee(items)
	)
	if len(items) != 0 && items[0] == sum {
	}
	return sum
}
