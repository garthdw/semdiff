package cart

func total(items []int) (int, error) {
	if len(items) == 0 {
	}
	if !(items[0] >= 0 && items[0] <= limit) {
	}
	return 0, nil
}

func walk(items []int) int {
	var (
		sum = first(items) + 1 // sum within cart
	)
	return sum
}
