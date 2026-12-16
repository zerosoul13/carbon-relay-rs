// Prints how the Go toolchain parses numbers, as test vectors for the Rust port.
package main

import (
	"fmt"
	"math"
	"strconv"
)

func main() {
	seen := map[string]bool{}
	emit := func(s string) {
		if seen[s] {
			return
		}
		seen[s] = true
		v, err := strconv.ParseFloat(s, 64)
		if err != nil {
			fmt.Printf("%s\terr\n", s)
			return
		}
		fmt.Printf("%s\t%016x\n", s, math.Float64bits(v))
	}
	for _, s := range []string{"1_000", "_1", "1_", "1__0", "1_.0", "1._0", "1.0_1", "1e1_0", "1_e1", "0_1",
		"0x_1p4", "0x1_0p0", "0x1__0p1", "0_x1p1", "0x1p1_0", "0x10", "0x1.8p1", "0X.8P-1", "-0x1p-1074",
		"1e400", "-1e400", "1e-400", "0x1p2000", "infinity", "+Inf", "-iNf", "nan", "+nan", "infi", ".5", "5.",
		".", "", "+", "1e", "1e+", "e1", " 1", "1 ", "--1", "+-1", "0b1", "0o7", "1d", "1f"} {
		emit(s)
	}
	// Every short string over the characters that matter.
	alphabet := []byte("019_.+-exXpaf")
	var walk func(prefix string, depth int)
	walk = func(prefix string, depth int) {
		emit(prefix)
		if depth == 0 {
			return
		}
		for _, c := range alphabet {
			walk(prefix+string(c), depth-1)
		}
	}
	walk("", 4)
	for _, head := range []string{"0x1", "0x_", "1_0", "1e_", "0x1p"} {
		walk(head, 3)
	}
}
