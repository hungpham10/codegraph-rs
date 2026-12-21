package specshop

import "testing"

func TestUncovered(t *testing.T) {
	if uncoveredFunc(1) != 2 {
		t.Fatal("bad")
	}
}
