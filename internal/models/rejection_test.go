package models

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestCommandCodeShowsWhyItFailed(t *testing.T) {
	const detail = `{"error":{"message":"model is not on your plan"}}`
	for _, kind := range []Kind{CommandCode, CommandCodeSub} {
		for _, test := range []struct {
			status int
			want   string
		}{
			{400, "HTTP 400: " + detail},
			// A success status with a plain error body is not a stream.
			{200, "stream ended without a terminal event: " + detail},
		} {
			url := answer(t, test.status, detail).URL + "/chat/completions"
			_, _, err := collect(t, routeProvider(t, kind, "fixture", url))
			if err == nil || !strings.HasSuffix(err.Error(), test.want) {
				t.Error(kind, test.status, err)
			}
		}
	}
}

func TestModelListAndLoginPollShowTheProviderText(t *testing.T) {
	url := answer(t, 502, "gateway is down for fixture-key").URL
	_, err := FetchModels(t.Context(), OpenAI, NewSecret("fixture-key"), url+"/chat/completions")
	if err == nil || !strings.HasSuffix(err.Error(), "HTTP 502: gateway is down for [REDACTED]") {
		t.Error(err)
	}
	flow, err := DeviceFlowFor(url)
	must(t, err)
	_, err = flow.Poll(t.Context(), &DeviceAuthorization{})
	if err == nil || !strings.Contains(err.Error(), "HTTP 502: gateway is down") {
		t.Error(err)
	}
	_, err = parseDeviceToken([]byte(`{"error":"bad device-fixture"}`), NewSecret("device-fixture"))
	if err == nil || !strings.Contains(err.Error(), "bad [REDACTED]") {
		t.Error(err)
	}
}

// Callers without a session, such as the API proxy, still send a stable id.
func TestCommandCodeAlwaysSendsASessionID(t *testing.T) {
	for _, kind := range []Kind{CommandCode, CommandCodeSub} {
		var sent []string
		server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			sent = append(sent, r.Header.Get("CommandCode-Session-Id"))
			w.WriteHeader(400)
		}))
		provider := routeProvider(t, kind, "fixture", server.URL+"/chat/completions")
		_, _, _ = collect(t, provider)
		_, _, _ = collect(t, provider)
		server.Close()
		if len(sent) != 2 || !strings.HasPrefix(sent[0], "spore-") || sent[0] != sent[1] {
			t.Error(kind, sent)
		}
	}
}

func TestTransportFailureShowsTheCauseWithoutTheURL(t *testing.T) {
	_, _, err := collect(t, testProvider(t, "http://127.0.0.1:1/private-path"))
	if err == nil || !strings.Contains(err.Error(), "connection failed: ") ||
		!strings.Contains(err.Error(), "connection refused") || strings.Contains(err.Error(), "private-path") {
		t.Error(err)
	}
}
