package cart

import "testing"

func TestFormatPrice(t *testing.T) {
	if FormatPrice(1) != "€1.00" {
		t.Fatal("bad")
	}
}

func BenchmarkFormatPrice(b *testing.B) {
	for i := 0; i < b.N; i++ {
		FormatPrice(1)
	}
}

func ExampleFormatPrice() {
	FormatPrice(2)
}
