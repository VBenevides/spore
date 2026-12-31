package models

import (
	"net/http"
	"net/url"
	"testing"
	"time"
)

func TestNumericResponseBounds(t *testing.T) {
	for _, input := range []string{"null", "false", "-1", "65536", "18446744073709551615"} {
		v, err := parseValue([]byte(input))
		if err != nil {
			t.Fatal(err)
		}
		if n, ok := shortStatus(v); ok || n != 0 {
			t.Errorf("%s: status=%d valid=%v", input, n, ok)
		}
	}
	for _, input := range []string{"0", "65535"} {
		v, err := parseValue([]byte(input))
		if err != nil {
			t.Fatal(err)
		}
		if _, ok := shortStatus(v); !ok {
			t.Errorf("%s: rejected status", input)
		}
	}
	for _, input := range []string{"18446744073709551615", "9223372036854775808", "bad"} {
		if delay, ok := retryDelay(http.Header{"Retry-After": {input}}, 0); ok || delay != 0 {
			t.Errorf("%s: delay=%v valid=%v", input, delay, ok)
		}
	}
	if delay, ok := retryDelay(http.Header{"Retry-After": {"0"}}, 0); !ok || delay != 0 {
		t.Errorf("zero: delay=%v valid=%v", delay, ok)
	}
	base, err := url.Parse("https://console.test")
	if err != nil {
		t.Fatal(err)
	}
	prefix := `{"device_code":"d","user_code":"u","verification_uri":"/device",`
	for _, fields := range []string{`"expires_in":0}`, `"interval":0}`} {
		if _, err := parseDeviceCode([]byte(prefix+fields), base); err == nil {
			t.Errorf("accepted missing or zero expiry: %s", fields)
		}
	}
	auth, err := parseDeviceCode([]byte(prefix+`"expires_in":18446744073709551615,"interval":18446744073709551615}`), base)
	if err != nil {
		t.Fatal(err)
	}
	if auth.ExpiresIn != maxDeviceCodeLifetime || auth.Interval != time.Minute {
		t.Errorf("unbounded authorization: expiry=%v interval=%v", auth.ExpiresIn, auth.Interval)
	}
}
