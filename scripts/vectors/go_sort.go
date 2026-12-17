// Run with: cd upstream && go run ../scripts/vectors/go_sort.go > ../crates/relay/testdata/go_sort.tsv
//
// Each line: the keys to sort, then the original positions in the order sort.Sort leaves them.
package main

import (
	"fmt"
	"math/rand"
	"sort"
	"strconv"
	"strings"
)

type item struct{ key, id int }
type items []item

func (s items) Len() int           { return len(s) }
func (s items) Swap(i, j int)      { s[i], s[j] = s[j], s[i] }
func (s items) Less(i, j int) bool { return s[i].key < s[j].key }

func emit(keys []int) {
	s := make(items, len(keys))
	in := make([]string, len(keys))
	for i, k := range keys {
		s[i] = item{k, i}
		in[i] = strconv.Itoa(k)
	}
	sort.Sort(s)
	out := make([]string, len(keys))
	for i, it := range s {
		out[i] = strconv.Itoa(it.id)
	}
	fmt.Printf("%s\t%s\n", strings.Join(in, ","), strings.Join(out, ","))
}

func main() {
	r := rand.New(rand.NewSource(1))
	for _, n := range []int{2, 12, 13, 49, 50, 100, 200, 400, 1000} {
		for _, spread := range []int{1, 3, 100, 1 << 20} {
			random := make([]int, n)
			up := make([]int, n)
			down := make([]int, n)
			// A sorted ring with a new node appended, as the relay builds it.
			appended := make([]int, n)
			for i := range random {
				random[i] = r.Intn(spread)
				up[i] = i % spread
				down[i] = (n - i) % spread
				appended[i] = r.Intn(spread)
			}
			sort.Ints(up)
			sort.Ints(appended[:n/2])
			emit(random)
			emit(up)
			emit(down)
			emit(appended)
		}
	}
}
