package index

import "testing"

func TestIndex(t *testing.T) {
	if Index() != 3 {
		t.Fatal("bad")
	}
}

func ExportedHelper() int {
	return 4
}

func (c *cursor) Reset() {}
