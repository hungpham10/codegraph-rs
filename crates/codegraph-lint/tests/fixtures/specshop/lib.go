package specshop

func coveredFunc(n int) int {
	i := 0
	for i < n {
		i++
	}
	return i
}

func uncoveredFunc(n int) int {
	return n + 1
}
