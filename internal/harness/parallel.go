package harness

import (
	"runtime"
	"sync"
	"sync/atomic"
)

// forEachIndex calls work for each index below count, on up to all processors.
// work must not change state that another index uses.
func forEachIndex(count int, work func(int)) {
	workers := min(runtime.GOMAXPROCS(0), count)
	if workers < 2 {
		for i := range count {
			work(i)
		}
		return
	}
	var next atomic.Int64
	var group sync.WaitGroup
	for range workers {
		group.Go(func() {
			for i := int(next.Add(1)) - 1; i < count; i = int(next.Add(1)) - 1 {
				work(i)
			}
		})
	}
	group.Wait()
}
