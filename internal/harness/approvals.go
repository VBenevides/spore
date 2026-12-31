// Server approval waiters with optional exact, persistent grants. Requests
// and replies never mint session-wide authority.
package harness

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json/jsontext"
	"sync"
	"time"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
)

type approvalReply struct {
	allow    bool
	remember bool
}

type pendingApproval struct {
	id     string
	digest string
	reply  chan approvalReply
}

type approvalState struct {
	session    string
	revision   string
	generation uint64
	pending    *pendingApproval
	grants     *ApprovalGrants
}

// Approvals coordinates one pending approval per session.
type Approvals struct {
	mu    sync.Mutex
	state approvalState
}

func approvalDenied(message string) error {
	return &sandbox.Error{Kind: sandbox.KindDenied, Message: message}
}

func approvalHash(value jsontext.Value) string {
	sum := sha256.Sum256([]byte(string(value)))
	return hex.EncodeToString(sum[:])
}

func digestHex(data []byte) string {
	sum := sha256.Sum256(data)
	return hex.EncodeToString(sum[:])
}

func grantDigest(tool, scope string) string {
	payload := canonicalObject(map[string]jsontext.Value{
		"tool":  jsontext.Value(sortedJSONString(tool)),
		"scope": jsontext.Value(sortedJSONString(scope)),
	})
	return digestHex([]byte(payload))
}

// NewApprovals creates a gate with no persistent grants.
func NewApprovals(session string, policyValue jsontext.Value) *Approvals {
	return NewApprovalsWithGrants(session, policyValue, DisabledApprovalGrants())
}

// NewApprovalsWithGrants creates a gate backed by a grant store.
func NewApprovalsWithGrants(session string, policyValue jsontext.Value, grants *ApprovalGrants) *Approvals {
	canonical := policyValue
	if normalized, ok := canonicalToolArguments(policyValue); ok {
		canonical = normalized
	}
	return &Approvals{state: approvalState{
		session:  session,
		revision: approvalHash(canonical),
		grants:   grants,
	}}
}

// Select changes the active session and cancels any pending approval.
func (a *Approvals) Select(session string) error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.state.generation == ^uint64(0) {
		return approvalDenied("approval generation exhausted")
	}
	a.dropPendingLocked()
	a.state.generation++
	a.state.session = session
	return nil
}

// Close cancels any pending approval without changing the session.
func (a *Approvals) Close() error {
	a.mu.Lock()
	defer a.mu.Unlock()
	if a.state.generation == ^uint64(0) {
		return approvalDenied("approval generation exhausted")
	}
	a.dropPendingLocked()
	a.state.generation++
	return nil
}

// dropPendingLocked fails the pending waiter and clears it.
func (a *Approvals) dropPendingLocked() {
	if pending := a.state.pending; pending != nil {
		close(pending.reply)
		a.state.pending = nil
	}
}

// Session reports the session that owns the pending approval.
func (a *Approvals) Session() (string, error) {
	a.mu.Lock()
	defer a.mu.Unlock()
	return a.state.session, nil
}

// Answer resolves a pending approval once.
func (a *Approvals) Answer(session, id, digest string, allow bool) error {
	return a.AnswerRemember(session, id, digest, allow, false)
}

// AnswerRemember resolves a pending approval and optionally persists a grant.
func (a *Approvals) AnswerRemember(session, id, digest string, allow, remember bool) error {
	a.mu.Lock()
	pending := a.state.pending
	if a.state.session != session || pending == nil || pending.id != id || pending.digest != digest {
		a.mu.Unlock()
		return approvalDenied("stale or changed approval identity")
	}
	a.state.pending = nil
	reply := pending.reply
	a.mu.Unlock()
	select {
	case reply <- approvalReply{allow: allow, remember: allow && remember}:
		return nil
	default:
		return approvalDenied("approval waiter closed")
	}
}

func approvalRandomID() string {
	var data [16]byte
	if _, err := rand.Read(data[:]); err != nil {
		panic(err)
	}
	return "approval-" + hex.EncodeToString(data[:])
}

func riskName(risk policy.Risk) string {
	switch risk {
	case policy.RiskMedium:
		return "medium"
	case policy.RiskHigh:
		return "high"
	}
	return "low"
}

// Request is the agent approval gate without guard context.
func (a *Approvals) Request(ctx context.Context, call models.ToolCall, ask *policy.Ask, events chan<- agent.Event) (jsontext.Value, error) {
	return a.RequestWithContext(ctx, call, ask, events)
}

// RequestWithContext asks the client and waits for an answer.
func (a *Approvals) RequestWithContext(ctx context.Context, call models.ToolCall, context *policy.Ask, events chan<- agent.Event) (jsontext.Value, error) {
	if ctx.Err() != nil {
		return nil, sandbox.ErrCancelled
	}
	arguments, ok := canonicalToolArguments(call.Arguments)
	if call.Arguments.Kind() != '{' || !ok || len(arguments) > 16_000 || len(call.Name) > 128 || len(call.ID) > 256 {
		return nil, approvalDenied("approval input exceeds bounds")
	}
	call.Arguments = arguments
	keyTool, keyScope, hasKey := ApprovalGrantKey(call)
	if hasKey {
		a.mu.Lock()
		allowed := a.state.grants.Allows(keyTool, keyScope)
		session := a.state.session
		revision := a.state.revision
		a.mu.Unlock()
		if allowed {
			return canonicalObject(map[string]jsontext.Value{
				"session":         jsontext.Value(sortedJSONString(session)),
				"digest":          jsontext.Value(sortedJSONString(grantDigest(keyTool, keyScope))),
				"policy_revision": jsontext.Value(sortedJSONString(revision)),
				"decision":        jsontext.Value(`"allow_always"`),
			}), nil
		}
	}
	riskValue := jsontext.Value("null")
	reasons := []jsontext.Value{}
	operations := []jsontext.Value{}
	var matched any = nil
	if context != nil {
		riskValue = jsontext.Value(sortedJSONString(riskName(context.Risk)))
		for _, value := range context.Reasons {
			reasons = append(reasons, jsontext.Value(sortedJSONString(value)))
		}
		for _, value := range context.Operations {
			operations = append(operations, jsontext.Value(sortedJSONString(value)))
		}
		if context.MatchedRule != "" {
			matched = context.MatchedRule
		}
	}
	matchedRaw := jsontext.Value("null")
	if matched != nil {
		matchedRaw = jsontext.Value(sortedJSONString(matched.(string)))
	}
	guard := canonicalObject(map[string]jsontext.Value{
		"risk":         riskValue,
		"reasons":      jsontext.Value("[" + joinRawValues(reasons) + "]"),
		"operations":   jsontext.Value("[" + joinRawValues(operations) + "]"),
		"matched_rule": matchedRaw,
	})
	reply := make(chan approvalReply, 1)
	id := approvalRandomID()
	a.mu.Lock()
	if a.state.pending != nil {
		a.mu.Unlock()
		return nil, approvalDenied("another approval is pending")
	}
	state := a.state
	digestInput := canonicalObject(map[string]jsontext.Value{
		"session":         jsontext.Value(sortedJSONString(state.session)),
		"generation":      jsontext.Value(encodeUint(state.generation)),
		"policy_revision": jsontext.Value(sortedJSONString(state.revision)),
		"id":              jsontext.Value(sortedJSONString(id)),
		"tool_id":         jsontext.Value(sortedJSONString(call.ID)),
		"name":            jsontext.Value(sortedJSONString(call.Name)),
		"arguments":       call.Arguments,
		"guard":           guard,
	})
	digest := digestHex([]byte(string(digestInput)))
	a.state.pending = &pendingApproval{id: id, digest: digest, reply: reply}
	request := canonicalObject(map[string]jsontext.Value{
		"session":         jsontext.Value(sortedJSONString(state.session)),
		"generation":      jsontext.Value(encodeUint(state.generation)),
		"id":              jsontext.Value(sortedJSONString(id)),
		"digest":          jsontext.Value(sortedJSONString(digest)),
		"policy_revision": jsontext.Value(sortedJSONString(state.revision)),
		"tool_id":         jsontext.Value(sortedJSONString(call.ID)),
		"name":            jsontext.Value(sortedJSONString(call.Name)),
		"arguments":       call.Arguments,
		"risk":            riskValue,
		"reasons":         jsontext.Value("[" + joinRawValues(reasons) + "]"),
		"operations":      jsontext.Value("[" + joinRawValues(operations) + "]"),
		"matched_rule":    matchedRaw,
		"choices":         jsontext.Value(`["deny","allow_once","allow_always"]`),
		"default":         jsontext.Value(`"deny"`),
	})
	a.mu.Unlock()
	defer func() {
		a.mu.Lock()
		if a.state.pending != nil && a.state.pending.id == id {
			a.state.pending = nil
		}
		a.mu.Unlock()
	}()
	timer := time.NewTimer(5 * time.Second)
	defer timer.Stop()
	delivered := false
	func() {
		defer func() {
			if recover() != nil {
				delivered = false
			}
		}()
		select {
		case <-ctx.Done():
			return
		case <-timer.C:
			return
		case events <- agent.ApprovalRequestedEvent{Request: request}:
			delivered = true
		}
	}()
	if !delivered {
		if ctx.Err() != nil {
			return nil, sandbox.ErrCancelled
		}
		return nil, approvalDenied("approval event consumer stalled")
	}
	select {
	case <-ctx.Done():
		return nil, sandbox.ErrCancelled
	case answer, ok := <-reply:
		if !ok {
			if ctx.Err() != nil {
				return nil, sandbox.ErrCancelled
			}
			return nil, approvalDenied("approval owner closed")
		}
		if ctx.Err() != nil {
			return nil, sandbox.ErrCancelled
		}
		if !answer.allow {
			return nil, approvalDenied("tool call denied by user")
		}
		a.mu.Lock()
		defer a.mu.Unlock()
		if requestSession, _ := requestField(request, "session"); requestSession != a.state.session ||
			requestPolicyRevision(request) != a.state.revision ||
			requestGeneration(request) != a.state.generation {
			return nil, approvalDenied("approval context changed")
		}
		if answer.remember {
			if !hasKey {
				return nil, approvalDenied("approval grant key unavailable")
			}
			if err := a.state.grants.Insert(keyTool, keyScope); err != nil {
				return nil, approvalDenied("approval grant could not be persisted")
			}
		}
		decision := "allow_once"
		if answer.remember {
			decision = "allow_always"
		}
		return canonicalObject(map[string]jsontext.Value{
			"id":              jsontext.Value(sortedJSONString(id)),
			"session":         jsontext.Value(sortedJSONString(a.state.session)),
			"digest":          jsontext.Value(sortedJSONString(digest)),
			"policy_revision": jsontext.Value(sortedJSONString(a.state.revision)),
			"decision":        jsontext.Value(sortedJSONString(decision)),
		}), nil
	}
}

func encodeUint(value uint64) string {
	var data [20]byte
	index := len(data)
	if value == 0 {
		return "0"
	}
	for value > 0 {
		index--
		data[index] = byte('0' + value%10)
		value /= 10
	}
	return string(data[index:])
}

func joinRawValues(values []jsontext.Value) string {
	out := ""
	for i, value := range values {
		if i > 0 {
			out += ","
		}
		out += string(value)
	}
	return out
}

func requestField(request jsontext.Value, name string) (string, bool) {
	o, ok := parseObject(request)
	if !ok {
		return "", false
	}
	return objectString(o, name)
}

func requestPolicyRevision(request jsontext.Value) string {
	value, _ := requestField(request, "policy_revision")
	return value
}

func requestGeneration(request jsontext.Value) uint64 {
	o, _ := parseObject(request)
	value, _ := objectUint(o, "generation")
	return value
}

var _ agent.ApprovalGate = (*Approvals)(nil)
