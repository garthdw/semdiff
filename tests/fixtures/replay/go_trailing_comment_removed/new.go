package report

func parse(input []byte) (*Report, bool) {
	report, err := parseJSON(input)
	// Plain-text test runners: `go test -v` and `cargo test`.
	report, err = parseVerbose(input)
	if err != nil {
		report, err = parseCargo(input)
	}
}
