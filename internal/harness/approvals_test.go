package harness

import (
	"context"
	"encoding/json/jsontext"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
)

func approvalCall() models.ToolCall {
	return models.ToolCall{ID: "call", Name: "write", Arguments: jsontext.Value(`{"path":"effect","content":"fixture"}`)}
}

func pendingApprovalCall(t *testing.T, owner *Approvals, call models.ToolCall, ctx context.Context) (<-chan struct {
	value jsontext.Value
	err   error
}, jsontext.Value) {
	t.Helper()
	events := make(chan agent.Event, 2)
	done := make(chan struct {
		value jsontext.Value
		err   error
	}, 1)
	go func() {
		value, err := owner.Request(ctx, call, nil, events)
		done <- struct {
			value jsontext.Value
			err   error
		}{value, err}
	}()
	event := <-events
	requested, ok := event.(agent.ApprovalRequestedEvent)
	if !ok {
		t.Fatalf("expected approval event, got %#v", event)
	}
	return done, requested.Request
}

func answerRequest(owner *Approvals, request jsontext.Value, allow, remember bool) error {
	o, ok := parseObject(request)
	if !ok {
		return approvalDenied("bad request")
	}
	session, _ := objectString(o, "session")
	id, _ := objectString(o, "id")
	digest, _ := objectString(o, "digest")
	return owner.AnswerRemember(session, id, digest, allow, remember)
}

func TestApprovalBindsIdentityPolicyAndConsumesOnce(t *testing.T) {
	owner := NewApprovals("session", jsontext.Value(`{"mode":"plan","tools":["write"]}`))
	done, request := pendingApprovalCall(t, owner, approvalCall(), context.Background())
	o, _ := parseObject(request)
	if defaultChoice, _ := objectString(o, "default"); defaultChoice != "deny" {
		t.Fatalf("default = %q", defaultChoice)
	}
	if string(o["choices"]) != `["deny","allow_once","allow_always"]` {
		t.Fatalf("choices = %s", o["choices"])
	}
	if string(o["arguments"]) != `{"content":"fixture","path":"effect"}` {
		t.Fatalf("arguments = %s", o["arguments"])
	}
	id, _ := objectString(o, "id")
	digest, _ := objectString(o, "digest")
	if owner.Answer("other", id, digest, true) == nil {
		t.Fatal("other session answered")
	}
	if owner.Answer("session", id, strings.Repeat("0", 64), true) == nil {
		t.Fatal("wrong digest answered")
	}
	if err := owner.Answer("session", id, digest, true); err != nil {
		t.Fatal(err)
	}
	if owner.Answer("session", id, digest, true) == nil {
		t.Fatal("answered twice")
	}
	result := <-done
	if result.err != nil {
		t.Fatal(result.err)
	}
	receipt, _ := parseObject(result.value)
	if decision, _ := objectString(receipt, "decision"); decision != "allow_once" {
		t.Fatalf("decision = %q", decision)
	}
	if receiptDigest, _ := objectString(receipt, "digest"); receiptDigest != digest {
		t.Fatalf("digest mismatch")
	}
	done, next := pendingApprovalCall(t, owner, approvalCall(), context.Background())
	nextObject, _ := parseObject(next)
	if nextID, _ := objectString(nextObject, "id"); nextID == id {
		t.Fatal("reused approval id")
	}
	if answerRequest(owner, request, true, false) == nil {
		t.Fatal("old request answered")
	}
	if err := answerRequest(owner, next, false, false); err != nil {
		t.Fatal(err)
	}
	if result := <-done; result.err == nil {
		t.Fatal("denial succeeded")
	}
}

func TestApprovalCancellationSessionChangesAndDisconnect(t *testing.T) {
	owner := NewApprovals("session", jsontext.Value(`{}`))
	ctx, cancel := context.WithCancel(context.Background())
	done, request := pendingApprovalCall(t, owner, approvalCall(), ctx)
	cancel()
	if result := <-done; result.err == nil {
		t.Fatal("cancelled approval succeeded")
	}
	if answerRequest(owner, request, true, false) == nil {
		t.Fatal("cancelled request answered")
	}
	done, request = pendingApprovalCall(t, owner, approvalCall(), context.Background())
	if err := owner.Select("next"); err != nil {
		t.Fatal(err)
	}
	if result := <-done; result.err == nil {
		t.Fatal("switched session approval succeeded")
	}
	if answerRequest(owner, request, true, false) == nil {
		t.Fatal("switched request answered")
	}
	done, request = pendingApprovalCall(t, owner, approvalCall(), context.Background())
	if err := owner.Close(); err != nil {
		t.Fatal(err)
	}
	if result := <-done; result.err == nil {
		t.Fatal("closed approval succeeded")
	}
	if answerRequest(owner, request, true, false) == nil {
		t.Fatal("closed request answered")
	}
	done, request = pendingApprovalCall(t, owner, approvalCall(), context.Background())
	if err := answerRequest(owner, request, true, false); err != nil {
		t.Fatal(err)
	}
	if err := owner.Select("next2"); err != nil {
		t.Fatal(err)
	}
	if result := <-done; result.err == nil {
		t.Fatal("changed context receipt succeeded")
	}
	closed := make(chan agent.Event)
	close(closed)
	if _, err := owner.Request(context.Background(), approvalCall(), nil, closed); err == nil {
		t.Fatal("disconnected event consumer succeeded")
	}
}

func TestApprovalGuardContextIsBoundToDigest(t *testing.T) {
	owner := NewApprovals("session", jsontext.Value(`{"mode":"guarded"}`))
	events := make(chan agent.Event, 2)
	done := make(chan error, 1)
	ask := &policy.Ask{Risk: policy.RiskHigh, Reasons: []string{"path is outside the workspace (outside_write)"}, Operations: []string{"write ../effect"}, MatchedRule: "outside_write"}
	go func() {
		_, err := owner.RequestWithContext(context.Background(), approvalCall(), ask, events)
		done <- err
	}()
	event := (<-events).(agent.ApprovalRequestedEvent)
	request := event.Request
	o, _ := parseObject(request)
	if risk, _ := objectString(o, "risk"); risk != "high" {
		t.Fatalf("risk = %q", risk)
	}
	if string(o["reasons"]) != `["path is outside the workspace (outside_write)"]` {
		t.Fatalf("reasons = %s", o["reasons"])
	}
	if string(o["operations"]) != `["write ../effect"]` {
		t.Fatalf("operations = %s", o["operations"])
	}
	if rule, _ := objectString(o, "matched_rule"); rule != "outside_write" {
		t.Fatalf("matched_rule = %q", rule)
	}
	if err := answerRequest(owner, request, true, false); err != nil {
		t.Fatal(err)
	}
	if err := <-done; err != nil {
		t.Fatal(err)
	}
}

func TestApprovalGrantsPersistAndScopeExactly(t *testing.T) {
	state := t.TempDir()
	workspace := t.TempDir()
	owner := NewApprovalsWithGrants("session", jsontext.Value(`{}`), OpenApprovalGrants(state, workspace))
	done, request := pendingApprovalCall(t, owner, approvalCall(), context.Background())
	if err := answerRequest(owner, request, true, true); err != nil {
		t.Fatal(err)
	}
	receiptValue := (<-done).value
	receipt, _ := parseObject(receiptValue)
	if decision, _ := objectString(receipt, "decision"); decision != "allow_always" {
		t.Fatalf("decision = %q", decision)
	}
	if !OpenApprovalGrants(state, workspace).Allows("write", "effect") {
		t.Fatal("grant not durable")
	}
	events := make(chan agent.Event, 1)
	changed := models.ToolCall{ID: "changed", Name: "write", Arguments: jsontext.Value(`{"path":"effect","content":"different"}`)}
	immediate, err := owner.Request(context.Background(), changed, nil, events)
	if err != nil {
		t.Fatal(err)
	}
	value, _ := parseObject(immediate)
	if decision, _ := objectString(value, "decision"); decision != "allow_always" {
		t.Fatalf("immediate decision = %q", decision)
	}
	if len(events) != 0 {
		t.Fatal("granted call emitted an event")
	}
}

func TestApprovalGrantsLimitsAndFailure(t *testing.T) {
	state := t.TempDir()
	workspace := t.TempDir()
	grants := OpenApprovalGrants(state, workspace)
	if err := grants.Insert("bash", "same"); err != nil {
		t.Fatal(err)
	}
	if err := grants.Insert("bash", "same"); err != nil {
		t.Fatal(err)
	}
	if !grants.Allows("bash", "same") || grants.Allows("bash", "same ") || grants.Allows("read", "same") {
		t.Fatal("grant matching was not exact")
	}
	for range approvalGrantsMaxEntries {
		if err := grants.Insert("bash", "scope-"+encodeUint(uint64(len(grants.grants)))); err != nil {
			t.Fatal(err)
		}
	}
	if len(grants.grants) != approvalGrantsMaxEntries || grants.Allows("bash", "same") {
		t.Fatal("bound did not evict oldest")
	}
	if grants.Insert("", "scope") == nil || grants.Insert("bash", "") == nil || grants.Insert(strings.Repeat("t", approvalGrantsMaxToolBytes+1), "scope") == nil || grants.Insert("bash", strings.Repeat("s", approvalGrantsMaxScope+1)) == nil {
		t.Fatal("invalid key accepted")
	}
	bash := models.ToolCall{ID: "c", Name: "bash", Arguments: jsontext.Value(`{"command":"cargo test"}`)}
	if tool, scope, ok := ApprovalGrantKey(bash); !ok || tool != "bash" || scope != "cargo test" {
		t.Fatal("bash key mismatch")
	}
	custom := models.ToolCall{ID: "c", Name: "custom", Arguments: jsontext.Value(`{"b":2,"a":1}`)}
	if tool, scope, ok := ApprovalGrantKey(custom); !ok || tool != "custom" || scope != `{"a":1,"b":2}` {
		t.Fatalf("custom key = %q %q %v", tool, scope, ok)
	}
	missing := filepath.Join(state, "missing")
	store := OpenApprovalGrants(missing, workspace)
	owner := NewApprovalsWithGrants("session", jsontext.Value(`{}`), store)
	done, request := pendingApprovalCall(t, owner, approvalCall(), context.Background())
	if err := answerRequest(owner, request, true, true); err != nil {
		t.Fatal(err)
	}
	if result := <-done; result.err == nil {
		t.Fatal("failed grant persistence allowed call")
	}
	if _, err := os.Stat(filepath.Join(state, approvalGrantsFile)); err != nil {
		t.Fatal(err)
	}
	// Public state fails closed.
	if err := os.Chmod(filepath.Join(state, approvalGrantsFile), 0o644); err != nil {
		t.Fatal(err)
	}
	if OpenApprovalGrants(state, workspace).Allows("bash", "same") {
		t.Fatal("public grants accepted")
	}
}
