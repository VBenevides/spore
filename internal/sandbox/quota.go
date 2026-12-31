package sandbox

import (
	"errors"
	"fmt"
	"strings"
	"sync/atomic"

	"github.com/VBenevides/spore/internal/protocol"
)

const mib = 1 << 20

// QuotaRequest is the quota that the user asks for. A nil field is no limit.
type QuotaRequest struct {
	protocol.Closed
	MaxProcesses *uint32 `json:"max_processes" wire:"default"`
	MemoryBytes  *uint64 `json:"memory_bytes" wire:"default"`
	CPUMillis    *uint32 `json:"cpu_millis" wire:"default"`
	TmpBytes     *uint64 `json:"tmp_bytes" wire:"default"`
}

func outside[T uint32 | uint64](value *T, low, high T) bool {
	return value != nil && (*value < low || *value > high)
}

// Validate checks the ranges.
func (q QuotaRequest) Validate() error {
	switch {
	case outside(q.MaxProcesses, 1, 16):
		return errors.New("quota max_processes must be 1 through 16")
	case outside(q.MemoryBytes, 16*mib, 16*1024*mib):
		return errors.New("quota memory_bytes must be 16 MiB through 16 GiB")
	case outside(q.CPUMillis, 50, 8000):
		return errors.New("quota cpu_millis must be 50 through 8000")
	case outside(q.TmpBytes, mib, 4096*mib):
		return errors.New("quota tmp_bytes must be 1 MiB through 4 GiB")
	}
	return nil
}

// QuotaCapabilities are the quota kinds that a backend enforces.
type QuotaCapabilities struct {
	AggregateProcesses bool `json:"aggregate_processes"`
	Memory             bool `json:"memory"`
	CPU                bool `json:"cpu"`
	Tmp                bool `json:"tmp"`
}

// QuotaReport states the enforced quota.
type QuotaReport struct {
	Backend                 string       `json:"backend"`
	Request                 QuotaRequest `json:"request"`
	AggregateProcesses      *uint32      `json:"aggregate_processes"`
	PerOperationMemoryBytes *uint64      `json:"per_operation_memory_bytes"`
	PerOperationCPUMillis   *uint32      `json:"per_operation_cpu_millis"`
	PerOperationTmpBytes    *uint64      `json:"per_operation_tmp_bytes"`
	AggregateMemoryBytes    *uint64      `json:"aggregate_memory_bytes"`
	Notes                   string       `json:"notes"`
}

// NewQuotaReport refuses a request that the backend cannot enforce.
func NewQuotaReport(request QuotaRequest, backend string, can QuotaCapabilities) (QuotaReport, error) {
	if err := request.Validate(); err != nil {
		return QuotaReport{}, err
	}
	var missing []string
	if request.MaxProcesses != nil && !can.AggregateProcesses {
		missing = append(missing, "max_processes")
	}
	if request.MemoryBytes != nil && !can.Memory {
		missing = append(missing, "memory_bytes")
	}
	if request.CPUMillis != nil && !can.CPU {
		missing = append(missing, "cpu_millis")
	}
	if request.TmpBytes != nil && !can.Tmp {
		missing = append(missing, "tmp_bytes")
	}
	if missing != nil {
		return QuotaReport{}, fmt.Errorf("backend %s cannot enforce requested quota %s; select a backend that enforces it or remove the limit",
			backend, strings.Join(missing, ", "))
	}
	report := QuotaReport{
		Backend:                 backend,
		Request:                 request,
		AggregateProcesses:      request.MaxProcesses,
		PerOperationMemoryBytes: request.MemoryBytes,
		PerOperationCPUMillis:   request.CPUMillis,
		PerOperationTmpBytes:    request.TmpBytes,
		Notes:                   "per-operation limits bound each concurrent operation; aggregate bounds apply to the environment",
	}
	if request.MaxProcesses != nil && request.MemoryBytes != nil {
		total := uint64(*request.MaxProcesses) * *request.MemoryBytes
		report.AggregateMemoryBytes = &total
	}
	return report, nil
}

// quotaLedger counts the operations that run.
type quotaLedger struct{ active atomic.Uint64 }

// acquire takes one place. A nil limit takes none. The result releases it.
func (l *quotaLedger) acquire(limit *uint32) (func(), error) {
	if limit == nil {
		return func() {}, nil
	}
	for {
		active := l.active.Load()
		if active >= uint64(*limit) {
			return nil, denied(fmt.Sprintf("execution quota reached: %d of %d concurrent operations are active", active, *limit))
		}
		if l.active.CompareAndSwap(active, active+1) {
			return func() { l.active.Add(^uint64(0)) }, nil
		}
	}
}
