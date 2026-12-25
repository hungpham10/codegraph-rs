package vacuousshop

func trueFunc(n int) int {
	for i := 0; i < n; i++ {
		i++
	}
	return i
}

func emptyFunc(n int) int {
	return n + 1
}

func realFunc(n int) int {
	if n > 0 {
		return n
	}
	return 0
}

func noParamFunc() int {
	return 42
}

func loopFunc(n int) int {
	i := 0
	for i < n {
		i++
	}
	return i
}
