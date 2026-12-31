package computeruse

import (
	"crypto/rand"
	"encoding/hex"
	"fmt"
	"math"
	"strings"
	"sync"
)

// Kind identifies an opaque object namespace, not an approval credential.
type Kind string

const (
	KindSession     Kind = "ses"
	KindWindow      Kind = "win"
	KindObservation Kind = "obs"
	KindSnapshot    Kind = "snap"
	KindFrame       Kind = "frame"
)

func (k Kind) valid() bool {
	return k == KindSession || k == KindWindow || k == KindObservation || k == KindSnapshot || k == KindFrame
}

type Epoch struct {
	mu         sync.RWMutex
	nonce      string
	generation uint64
}

func nonce() (string, *EngineError) {
	var b [16]byte
	if _, e := rand.Read(b[:]); e != nil {
		return "", Rejected(Internal)
	}
	return hex.EncodeToString(b[:]), nil
}
func NewEpoch() (*Epoch, *EngineError) {
	n, e := nonce()
	if e != nil {
		return nil, e
	}
	return &Epoch{nonce: n, generation: 1}, nil
}
func (e *Epoch) Generation() uint64 { e.mu.RLock(); defer e.mu.RUnlock(); return e.generation }
func (e *Epoch) Restart() *EngineError {
	e.mu.Lock()
	defer e.mu.Unlock()
	if e.generation == math.MaxUint64 || e.nonce == "" {
		return Rejected(Internal)
	}
	e.generation++
	return nil
}
func (e *Epoch) prefix(k Kind) string { return fmt.Sprintf("%s_%s_%016x_", k, e.nonce, e.generation) }
func (e *Epoch) Issue(k Kind) (string, *EngineError) {
	e.mu.RLock()
	defer e.mu.RUnlock()
	if !k.valid() || e.nonce == "" {
		return "", Rejected(InvalidRequest)
	}
	n, err := nonce()
	if err != nil {
		return "", err
	}
	return e.prefix(k) + n, nil
}

// Accepts also requires retained-object membership and owner checks at runtime.
func (e *Epoch) Accepts(k Kind, id string) bool {
	e.mu.RLock()
	defer e.mu.RUnlock()
	if !k.valid() || e.nonce == "" {
		return false
	}
	suffix, ok := strings.CutPrefix(id, e.prefix(k))
	return ok && len(suffix) == 32 && strings.Trim(suffix, "0123456789abcdef") == ""
}
