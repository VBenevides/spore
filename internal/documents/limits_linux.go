package documents

import (
	"runtime/debug"
	"syscall"
)

// limitProcess bounds the worker before it reads untrusted input. RLIMIT_DATA
// counts writable memory. RLIMIT_AS would also count the large address ranges
// that the Go runtime only reserves.
func limitProcess() error {
	const rlimitData, rlimitCore, rlimitFsize, rlimitCPU = syscall.RLIMIT_DATA, syscall.RLIMIT_CORE, syscall.RLIMIT_FSIZE, syscall.RLIMIT_CPU
	for resource, value := range map[int]uint64{rlimitData: memoryBytes, rlimitCPU: WorkerSeconds, rlimitCore: 0, rlimitFsize: 0} {
		if err := syscall.Setrlimit(resource, &syscall.Rlimit{Cur: value, Max: value}); err != nil {
			return err
		}
	}
	debug.SetMemoryLimit(memoryBytes * 3 / 4)
	return nil
}
