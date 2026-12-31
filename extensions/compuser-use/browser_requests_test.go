package computeruse

import "testing"

func TestBrowserRequestPolicyE1E3E6(t *testing.T) {
	policy := BrowserRequestPolicy{Network: true, Origins: []string{"http://127.0.0.1:8080", "http://169.254.169.254"}}
	if err := policy.Check("http://127.0.0.1:8080/page?q=1"); err != nil {
		t.Fatal(err)
	}
	for _, raw := range []string{
		"", "http://127.0.0.1:8081/", "https://127.0.0.1:8080/", "http://127.0.0.1:8080.evil.test/",
		"http://user@127.0.0.1:8080/", "file:///etc/passwd", "data:text/html,x", "http://169.254.169.254/",
	} {
		if policy.Check(raw) == nil {
			t.Error("allowed", raw)
		}
	}
	policy.Network = false
	wantCode(t, policy.Check("http://127.0.0.1:8080/"), PermissionDenied)
	wantCode(t, (BrowserRequestPolicy{}).Check("http://127.0.0.1:8080/"), PermissionDenied)
	// Credential services of AWS stay blocked even as an allowed origin.
	for _, raw := range []string{"http://[fd00:ec2::254]", "http://[fd00:ec2::23]"} {
		allowed := BrowserRequestPolicy{Network: true, Origins: []string{raw}}
		wantCode(t, allowed.Check(raw+"/"), PermissionDenied)
	}
}
