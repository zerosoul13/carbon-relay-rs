// Prints the frames upstream's pickle Destination sends, as test vectors for the Rust port.
package main

import (
	"encoding/hex"
	"fmt"
	"strings"

	"github.com/grafana/carbon-relay-ng/destination"
)

func main() {
	lines := []string{"a.b 1 1700000000", "a.b -1.5 0", "a.b 0 255", "a.b 1 256", "a.b 1 65535", "a.b 1 65536",
		"a.b 1 2147483647", "a.b 1 2147483648", "a.b 1 4294967295", "a.b NaN 1", "a.b +Inf 1", "a.b -Inf 1",
		"a.b 1e300 1", "a;t=v 3.14159 1700000000", "x 1 1", strings.Repeat("n", 255) + " 1 1",
		strings.Repeat("n", 256) + " 1 1", "quote'and\"back\\slash 1 1"}
	for _, line := range lines {
		dp, err := destination.ParseDataPoint([]byte(line))
		if err != nil {
			panic(err)
		}
		fmt.Printf("%s\t%s\n", line, hex.EncodeToString(destination.Pickle(dp)))
	}
}
