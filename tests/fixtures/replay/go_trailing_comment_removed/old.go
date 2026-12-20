package report

func parse(input []byte) (*Report, bool) {
	report, err := parseJSON(input)
	return nil, false // not a recognized format
}
