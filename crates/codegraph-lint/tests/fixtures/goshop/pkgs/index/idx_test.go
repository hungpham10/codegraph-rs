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

type fakeConn struct{}

func (self fakeConn) Close() error   { return nil }
func (self fakeConn) Begin() (int, error) { return 0, nil }

// Declared in a test file, but its name carries no mock/fake marker: the
// exemption keys on where the type is declared, not what it is called.
type prepareConn struct{}

func (self *prepareConn) Prepare(string) (int, error) { return 0, nil }
