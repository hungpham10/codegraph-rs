package ok

import "testing"

func TestHelper(t *testing.T) {
	if Helper() != 1 {
		t.Fatal("bad")
	}
}

func helper() int {
	return 0
}
