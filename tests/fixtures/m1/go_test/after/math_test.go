package math

import "testing"

func TestDouble(t *testing.T) {
	for _, n := range []int{1, 2, 3} {
		if Double(n) != n*2 {
			t.Fatal("bad")
		}
	}
}

func BenchmarkDouble(b *testing.B) {
	for i := 0; i < b.N; i++ {
		Double(i)
	}
}
