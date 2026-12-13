package p

func f() {
	var (
		a bytes.Buffer
		b *bufio.Writer
	)
	g(a, b)
}
