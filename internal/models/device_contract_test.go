package models

import (
	"encoding/base64"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

type consoleAnswer struct {
	status int
	body   string
}

type consoleRequest struct{ path, token, body string }

// console plays the scripted answers of a Console server.
func console(t *testing.T, answers ...consoleAnswer) (DeviceFlow, *[]consoleRequest) {
	t.Helper()
	requests := &[]consoleRequest{}
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		data, _ := io.ReadAll(r.Body)
		next := answers[min(len(*requests), len(answers)-1)]
		*requests = append(*requests, consoleRequest{r.URL.Path, strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer "), string(data)})
		w.WriteHeader(next.status)
		if _, err := io.WriteString(w, next.body); err != nil {
			t.Error(err)
		}
	}))
	t.Cleanup(server.Close)
	flow, err := DeviceFlowFor(server.URL + "/console")
	must(t, err)
	return flow, requests
}

func pending(t *testing.T) DeviceAuthorization {
	t.Helper()
	flow, _ := console(t, consoleAnswer{200, `{"device_code":"device-secret","user_code":"ABCD-EFGH","verification_uri_complete":"https://console.test/device?code=ABCD-EFGH","expires_in":300,"interval":5}`})
	authorization, err := flow.Start(t.Context())
	must(t, err)
	return authorization
}

func oldLogin() Credential {
	account, org := "account-old", "org-old"
	return Credential{OAuth: &OAuthCredential{NewSecret("old-access"), NewSecret("old-refresh"), 1, &account, &org}}
}

func organizations(ids ...string) consoleAnswer {
	list := []string{}
	for _, id := range ids {
		list = append(list, `{"id":"`+id+`","name":"N","avatarUrl":null,"blocked":false}`)
	}
	return consoleAnswer{200, "[" + strings.Join(list, ",") + "]"}
}

func hidden(t *testing.T, text string, secrets ...string) {
	t.Helper()
	for _, secret := range secrets {
		if strings.Contains(text, secret) {
			t.Error("shows", secret, text)
		}
	}
}

func TestDeviceStartRequestAndBounds(t *testing.T) {
	flow, requests := console(t, consoleAnswer{200, `{"device_code":"device-secret","user_code":"ABCD-EFGH","verification_uri":"/console/device","verification_uri_complete":"/console/device?client_id=opencode-cli&user_code=ABCD-EFGH","expires_in":99999,"interval":1}`})
	got, err := flow.Start(t.Context())
	must(t, err)
	want := flow.server.Scheme + "://" + flow.server.Host + "/console/device?client_id=opencode-cli&user_code=ABCD-EFGH"
	if got.UserCode != "ABCD-EFGH" || got.VerificationURL != want || got.ExpiresIn != maxDeviceCodeLifetime || got.Interval != time.Second {
		t.Error(got.VerificationURL, got.ExpiresIn, got.Interval)
	}
	sent := (*requests)[0]
	if sent.path != "/console/auth/device/code" || object_(t, sent.body)["client_id"] != openCodeClientID ||
		object_(t, sent.body)["supports_org_scope"] != true {
		t.Error(sent)
	}
	hidden(t, fmt.Sprintf("%v %+v", got, got), "device-secret", "ABCD-EFGH", "https")
}

func TestDeviceVerificationURLs(t *testing.T) {
	parse := func(members string) (string, error) {
		flow, _ := console(t, consoleAnswer{200, `{"device_code":"device-secret","user_code":"` +
			"ABCD-EFGH" + `",` + members + `,"expires_in":300}`})
		got, err := flow.Start(t.Context())
		return got.VerificationURL, err
	}
	for members, want := range map[string]string{
		`"verification_url":"https://console.test/device"`:                                                   "https://console.test/device?user_code=ABCD-EFGH",
		`"verification_uri":"https://console.test/device?x=1"`:                                               "https://console.test/device?x=1&user_code=ABCD-EFGH",
		`"verification_uri":"https://console.test/device?user_code=ALREADY&client_id=opencode-cli"`:          "https://console.test/device?user_code=ALREADY&client_id=opencode-cli",
		`"verification_uri_complete":"javascript:alert(1)","verification_uri":"https://console.test/device"`: "https://console.test/device?user_code=ABCD-EFGH",
	} {
		if got, err := parse(members); err != nil || got != want {
			t.Error(members, got, err)
		}
	}
	for members, want := range map[string]string{
		`"verification_uri":"","verification_url":""`:                "OpenCode response has no verification URL",
		`"verification_uri":"http://[::1"`:                           "OpenCode response verification URL is invalid",
		`"verification_uri":"javascript:alert(1)"`:                   "OpenCode response verification URL must use HTTP or HTTPS",
		`"verification_uri":"https://user:pass@console.test/device"`: "OpenCode response verification URL must not contain credentials",
	} {
		if _, err := parse(members); err == nil || err.Error() != "provider failed: "+want {
			t.Error(members, err)
		}
	}
	flow, _ := console(t, consoleAnswer{200, `{"device_code":"d","user_code":"AB CD/EF","verification_uri":"https://console.test/device","expires_in":300}`})
	got, err := flow.Start(t.Context())
	if err != nil || got.VerificationURL != "https://console.test/device?user_code=AB+CD%2FEF" {
		t.Error(got.VerificationURL, err)
	}
}

func TestDevicePollStates(t *testing.T) {
	authorization := pending(t)
	flow, _ := console(t,
		consoleAnswer{400, `{"error":"authorization_pending","error_description":"not yet"}`},
		consoleAnswer{400, `{"error":"slow_down"}`}, consoleAnswer{400, `{"error":"expired_token"}`},
		consoleAnswer{400, `{"error":"access_denied"}`},
		consoleAnswer{400, `{"error":"unexpected","error_description":"private-provider-text"}`})
	for _, want := range []struct {
		state    DeviceState
		interval time.Duration
	}{{DevicePending, 5 * time.Second}, {DeviceSlowDown, 10 * time.Second}, {DeviceExpired, 10 * time.Second}, {DeviceDenied, 10 * time.Second}} {
		got, err := flow.Poll(t.Context(), &authorization)
		if err != nil || got.State != want.state || authorization.Interval != want.interval {
			t.Error(got.State, authorization.Interval, err)
		}
	}
	_, err := flow.Poll(t.Context(), &authorization)
	if err == nil {
		t.Fatal("an unknown code passed")
	}
	if !strings.Contains(err.Error(), "private-provider-text") {
		t.Error(err)
	}
}

func TestDeviceAuthorizationScope(t *testing.T) {
	const token = `{"access_token":"access-secret","refresh_token":"refresh-secret","expires_in":3600,"accountId":"token-account"`
	poll := func(org string, user consoleAnswer, orgs consoleAnswer) (DevicePoll, []consoleRequest, error) {
		authorization := pending(t)
		flow, requests := console(t, consoleAnswer{200, token + org + "}"}, user, orgs)
		got, err := flow.Poll(t.Context(), &authorization)
		return got, *requests, err
	}
	user := consoleAnswer{200, `{"id":"account-1","email":"hidden@example.test","name":null,"role":"user"}`}
	got, requests, err := poll(`,"org_id":"org-1"`, user, organizations("org-1", "org-2"))
	must(t, err)
	oauth := got.Credential.OAuth
	if got.State != DeviceAuthorized || oauth.Access.Expose() != "access-secret" || oauth.Refresh.Expose() != "refresh-secret" ||
		*oauth.AccountID != "account-1" || *oauth.OrgID != "org-1" || oauth.ExpiresAt <= Now() {
		t.Error(got)
	}
	hidden(t, fmt.Sprintf("%v %+v", got, got), "access-secret", "refresh-secret")
	sent := object_(t, requests[0].body)
	if len(requests) != 3 || requests[0].path != "/console/auth/device/token" || sent["grant_type"] != deviceCodeGrant ||
		sent["device_code"] != "device-secret" || sent["client_id"] != openCodeClientID ||
		requests[1] != (consoleRequest{"/console/api/user", "access-secret", ""}) ||
		requests[2] != (consoleRequest{"/console/api/orgs", "access-secret", ""}) {
		t.Error(requests)
	}
	if got, _, err := poll("", user, organizations("only")); err != nil || *got.Credential.OAuth.OrgID != "only" {
		t.Error(got, err)
	}
	for _, test := range []struct {
		org, want string
		orgs      consoleAnswer
	}{{"", "multiple organizations", organizations("org-1", "org-2")}, {`,"org_id":"missing-org"`, "not available", organizations("org-1")}} {
		_, _, err := poll(test.org, user, test.orgs)
		if err == nil || !strings.Contains(err.Error(), test.want) {
			t.Fatal(test.want, err)
		}
		hidden(t, err.Error(), "access-secret")
	}
}

func TestDeviceUserAndOrganizationPayloads(t *testing.T) {
	account := func(body string) (string, error) {
		flow, _ := console(t, consoleAnswer{200, body})
		return flow.accountID(t.Context(), NewSecret("a"))
	}
	for body, want := range map[string]string{`{"id":"user_01"}`: "user_01", `{"user":{"id":"account-1"}}`: "account-1",
		`{"id":"flat-id","user":{"id":"nested-id"}}`: "flat-id"} {
		if got, err := account(body); err != nil || got != want {
			t.Error(body, got, err)
		}
	}
	for body, want := range map[string]string{`{"user":{}}`: "has no account id", `{"email":"u@example.test"}`: "has no account id",
		`{"id":""}`: "has no account id", `{"id":42}`: "has no account id", `{"id":"bad\nid"}`: "account id is invalid"} {
		if _, err := account(body); err == nil || !strings.Contains(err.Error(), want) {
			t.Error(body, err)
		}
	}
	orgs := func(body string) ([]string, error) {
		flow, _ := console(t, consoleAnswer{200, body})
		return flow.orgs(t.Context(), NewSecret("a"))
	}
	got, err := orgs(`{"orgs":[{"id":"org-1","name":"One"},{"id":"org-2"},{"id":"org-1","name":"duplicate"}]}`)
	if err != nil || !slices.Equal(got, []string{"org-1", "org-2"}) {
		t.Error(got, err)
	}
	for _, body := range []string{`[{"name":"missing id"}]`, `[{"id":"bad\nid"}]`, `{"orgs":[{"name":"missing id"}]}`, `{"not_orgs":[]}`} {
		if _, err := orgs(body); err == nil {
			t.Error("accepted", body)
		}
	}
	two := "org-2"
	if id, err := selectOrg(&two, got); err != nil || id != two {
		t.Error(id, err)
	}
}

func TestDeviceRefresh(t *testing.T) {
	refresh := func(answers ...consoleAnswer) (Credential, []consoleRequest, error) {
		flow, requests := console(t, answers...)
		got, err := flow.Refresh(t.Context(), oldLogin())
		return got, *requests, err
	}
	check := func(got Credential, err error, org string) {
		t.Helper()
		must(t, err)
		o := got.OAuth
		if o.Access.Expose() != "new-access" || o.Refresh.Expose() != "old-refresh" || *o.AccountID != "account-old" || *o.OrgID != org {
			t.Error(got, org)
		}
	}
	got, requests, err := refresh(consoleAnswer{200, `{"access_token":"new-access","expires_in":3600,"token_type":"Bearer"}`})
	check(got, err, "org-old")
	sent := object_(t, requests[0].body)
	if len(requests) != 1 || requests[0].path != "/console/auth/device/token" || sent["grant_type"] != "refresh_token" ||
		sent["refresh_token"] != "old-refresh" || sent["client_id"] != openCodeClientID {
		t.Error(requests)
	}
	// An unchanged organization needs no organization request.
	got, requests, err = refresh(consoleAnswer{200, `{"access_token":"new-access","expires_in":3600,"org_id":"org-old"}`})
	check(got, err, "org-old")
	if len(requests) != 1 {
		t.Error(requests)
	}
	got, requests, err = refresh(consoleAnswer{200, `{"access_token":"new-access","expires_in":3600,"org_id":"org-new"}`},
		organizations("org-old", "org-new"))
	check(got, err, "org-new")
	if len(requests) != 2 || requests[1] != (consoleRequest{"/console/api/orgs", "new-access", ""}) {
		t.Error(requests)
	}
	_, _, err = refresh(consoleAnswer{200, `{"access_token":"new-access","expires_in":3600,"org_id":"org-missing"}`},
		organizations("org-old"))
	if err == nil || !strings.Contains(err.Error(), "not available") {
		t.Fatal(err)
	}
	hidden(t, err.Error(), "new-access", "old-refresh")
	_, _, err = refresh(consoleAnswer{200, `{"access_token":"access","refresh_token":"refresh","expires_in":999999999}`})
	if err == nil {
		t.Fatal("an implausible expiry passed")
	}
	hidden(t, err.Error(), "999999999")
	if _, _, err := refresh(consoleAnswer{200, `{"access_token":"a"}`}); err == nil {
		t.Error("no expiry passed")
	}
	flow, _ := console(t, consoleAnswer{200, `{}`})
	if _, err := flow.Refresh(t.Context(), NewAPIKey("key")); err == nil {
		t.Error("an API key was refreshed")
	}
}

func TestDeviceTokenAliasesAndBadPayloads(t *testing.T) {
	for _, key := range []string{"org_id", "orgId", "orgID"} {
		got, err := parseDeviceToken([]byte(`{"access_token":"a","refresh_token":"r","expires_in":3600,"` + key + `":"org-1"}`))
		if err != nil || *got.Credential.OAuth.OrgID != "org-1" {
			t.Error(key, err)
		}
	}
	_, err := parseDeviceToken([]byte(`{"access_token":"private-token",`))
	if err == nil {
		t.Fatal("bad JSON passed")
	}
	hidden(t, err.Error(), "private-token")
	flow, _ := console(t, consoleAnswer{200, strings.Repeat(" ", maxDeviceBytes+1)})
	if _, err := flow.Start(t.Context()); err == nil || strings.Contains(err.Error(), "  ") {
		t.Error(err)
	}
	for _, kind := range []Kind{OpenAI, Anthropic, Codex, Claude, OpenCode} {
		if _, err := NewDeviceFlow(kind); err == nil {
			t.Error(kind)
		}
	}
}

func TestReasoningCutKeepsCharacters(t *testing.T) {
	for _, input := range []string{"ASCII", "éé", "界界", "🦀🦀", "aé界🦀z"} {
		for limit := range len(input) + 2 {
			end := min(limit, len(input))
			for end < len(input) && input[end]&0xc0 == 0x80 {
				end--
			}
			if got := truncateUTF8(input, limit); got != input[:end] {
				t.Error(input, limit, got)
			}
		}
	}
	if got := truncateUTF8(strings.Repeat("a", maxReasoningBytes-1)+"é", maxReasoningBytes); len(got) != maxReasoningBytes-1 {
		t.Error(len(got))
	}
	plan := ReasoningPlan{Supported: []ReasoningEffort{EffortNone, EffortLow, EffortHigh, EffortMax}, Style: StyleChat}
	if wire, ok := plan.Wire(EffortLow); !ok || wire != "low" || plan.SupportedText() != "none, low, high, max" {
		t.Error(wire, plan.SupportedText())
	}
}

func TestEventDecoder(t *testing.T) {
	const input = "data: é界🦀\r\ndata: second\r\n\r\n: comment\ndata: next\n\ndata: [DONE]\n\n"
	for _, size := range []int{1, 2, 3, 16, 1024, 65536} {
		var d decoder
		events := []string{}
		for chunk := range slices.Chunk([]byte(input), size) {
			got, err := d.push(chunk)
			must(t, err)
			events = append(events, got...)
		}
		if !slices.Equal(events, []string{"é界🦀\nsecond", "next", "[DONE]"}) || len(d.buffer) != 0 {
			t.Error(size, events)
		}
	}
	long := strings.Repeat("x", 65536)
	var d decoder
	events := []string{}
	for _, b := range []byte("data: " + long + "\n\n") {
		got, err := d.push([]byte{b})
		must(t, err)
		events = append(events, got...)
	}
	if !slices.Equal(events, []string{long}) {
		t.Error("the long line", len(events))
	}
	got, err := d.push([]byte(strings.Repeat("data: short\n\n", 4096)))
	if err != nil || len(got) != 4096 || slices.ContainsFunc(got, func(s string) bool { return s != "short" }) {
		t.Error(len(got), err)
	}
	if _, err := new(decoder).push([]byte("data: \xff\n\n")); err == nil {
		t.Error("invalid UTF-8 passed")
	}
	var full decoder
	if _, err := full.push([]byte(strings.Repeat("x", 1<<20))); err != nil {
		t.Error(err)
	}
	if _, err := full.push([]byte("x")); err == nil {
		t.Error("an oversized line passed")
	}
	var many decoder
	line := []byte("data: " + strings.Repeat("x", 600_000) + "\n")
	if _, err := many.push(line); err != nil {
		t.Error(err)
	}
	if _, err := many.push(line); err == nil {
		t.Error("an oversized event passed")
	}
}

func TestTransportDiagnosticHidesTheURL(t *testing.T) {
	_, cause := http.Get("http://127.0.0.1:1/secret-path?token=abc123")
	if cause == nil {
		t.Fatal("the request passed")
	}
	failure := &Error{Kind: RetryExhausted, Attempts: 3, Source: &Error{Kind: Transport, Message: "connection failed", Err: cause}}
	text := string(failure.Diagnostic())
	hidden(t, text, "abc123", "secret-path")
	got := object_(t, text)
	causes, _ := at(got, "source", "causes").([]any)
	if at(got, "kind") != "retry_exhausted" || at(got, "source", "kind") != "transport" ||
		at(got, "source", "is_connect") != true || len(causes) == 0 {
		t.Error(text)
	}
}

func TestRouteUnavailableAndQuotaClasses(t *testing.T) {
	rejectedWith := func(status int) *Error {
		return &Error{Kind: ProviderRejected, Status: status, Message: "request rejected"}
	}
	for _, err := range []*Error{rejectedWith(401), rejectedWith(403), invalidRequest(NoAPIKey), invalidRequest(SubscriptionRoute),
		invalidRequest(NoModelList), {Kind: RetryExhausted, Attempts: 3, Source: invalidRequest(NoAPIKey)}} {
		if !err.IsRouteUnavailable() {
			t.Error(err)
		}
	}
	for _, err := range []*Error{ErrQuota, ErrContextLimit, {Kind: ProviderFailed, Message: "ordinary"},
		invalidRequest("request rejected (tools)"), rejectedWith(500)} {
		if err.IsRouteUnavailable() {
			t.Error(err)
		}
	}
	wrapped := &Error{Kind: RetryExhausted, Attempts: 3, Source: ErrQuota}
	if !wrapped.IsQuota() || (&Error{Kind: ProviderFailed}).IsQuota() || !errors.Is(ErrQuota, ErrQuota) {
		t.Error("quota")
	}
}

func TestAssistantReasoningReplay(t *testing.T) {
	reply := Reply{Text: "answer", Reasoning: "plan"}
	if got := string(AssistantMessage(reply, true).ProviderData); got != `{"spore_reasoning":"plan"}` {
		t.Error(got)
	}
	if AssistantMessage(reply, false).ProviderData != nil || AssistantMessage(Reply{Text: "answer"}, true).ProviderData != nil {
		t.Error("data was invented")
	}
	reply.ProviderData = []byte(`{"provider":"openai","items":[]}`)
	if got := string(AssistantMessage(reply, true).ProviderData); got != string(reply.ProviderData) {
		t.Error(got)
	}
}

func TestImageBase64IsStrict(t *testing.T) {
	payload := []byte("\x89PNG\r\n\x1a\n")
	for _, size := range []int{1, 2, 3, 4, 5, 6, 64, 1000} {
		data := append(slices.Clone(payload), make([]byte, size)...)
		image, err := NewImagePart("image/png", data, nil)
		must(t, err)
		got, err := image.Bytes()
		if image.Data != base64.StdEncoding.EncodeToString(data) || err != nil || string(got) != string(data) {
			t.Error(size, err)
		}
	}
	for _, data := range []string{"", "A", "AAA", "AAAA=", "AA=A", "AB==", "AAB=", "****", "AA==AA==", "AAA===", "AA\x7f=="} {
		if (ImagePart{MediaType: "image/png", Data: data}).Validate() == nil {
			t.Error("accepted", data)
		}
	}
	image, err := NewImagePart("image/png", append(slices.Clone(payload), make([]byte, 4096)...), nil)
	must(t, err)
	corrupt, other := image, image
	middle := len(image.Data) / 2
	corrupt.Data = image.Data[:middle] + "*" + image.Data[middle+1:]
	other.MediaType = "image/jpeg"
	if corrupt.Validate() == nil || other.Validate() == nil {
		t.Error("a corrupt image passed")
	}
}

func TestRequestWireBytesAndSharing(t *testing.T) {
	request := Request{System: "s", Messages: []Message{UserMessage("one"), ToolMessage("id", "two", true)},
		Tools: []ToolDefinition{}, MaxOutputTokens: 1}
	data, err := protocol.Encode(request)
	want := `{"max_output_tokens":1,"messages":[` +
		`{"is_error":false,"provider_data":null,"role":"user","text":"one","tool_call_id":null,"tool_calls":[]},` +
		`{"is_error":true,"provider_data":null,"role":"tool","text":"two","tool_call_id":"id","tool_calls":[]}` +
		`],"system":"s","tools":[]}`
	if err != nil || string(data) != want {
		t.Error(string(data), err)
	}
	var back Request
	must(t, json.Unmarshal(data, &back))
	// Removing images from a request without images copies nothing.
	stored := request
	if request.StripImages() != 0 || &stored.Messages[0] != &request.Messages[0] {
		t.Error("the messages were copied")
	}
}

func TestLongImagePayloadsAndSharedStrip(t *testing.T) {
	data := make([]byte, 10_000)
	copy(data, "\x89PNG\r\n\x1a\n")
	image, err := NewImagePart("image/png", data, nil)
	must(t, err)
	for _, bad := range []string{image.Data[:4092] + "AA==" + image.Data[4096:], image.Data[:9000] + "*" + image.Data[9001:]} {
		if (ImagePart{MediaType: "image/png", Data: bad}).Validate() == nil {
			t.Error("a corrupt long payload passed")
		}
	}
	// Removing images must not change a request that shares the messages.
	message := UserMessage("x")
	message.Images = []ImagePart{image}
	request := Request{Messages: []Message{message}}
	stored := request
	if request.StripImages() != 1 || len(stored.Messages[0].Images) != 1 || stored.Messages[0].Text != "x" {
		t.Error("the shared messages changed")
	}
}
