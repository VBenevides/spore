package policy

import (
	"fmt"
	"slices"
	"strings"
	"testing"
)

func TestPolicyCapsAreValidated(t *testing.T) {
	many := slices.Repeat([]string{"x"}, maxRules+1)
	long := []string{strings.Repeat("x", maxPatternLen+1)}
	for _, change := range []func(*GuardPolicy){
		func(p *GuardPolicy) { p.BashAllow = many },
		func(p *GuardPolicy) { p.BashDeny = long },
		func(p *GuardPolicy) { p.ProtectedPaths = many },
	} {
		policy := DefaultGuardPolicy()
		change(&policy)
		if _, err := NewGuard(policy); err == nil {
			t.Fatal("cap accepted")
		}
	}
}

func TestDenyListErrorsNameTheRow(t *testing.T) {
	rows := []string{}
	for index := range 33 {
		rows = append(rows, fmt.Sprintf("/x/%d", index))
	}
	for want, lists := range map[string]DenyPaths{
		"deny_read has 33 rows":          {DenyRead: rows},
		"deny_write[0] is empty":         {DenyWrite: []string{""}},
		"allow_exceptions[0] is invalid": {AllowExceptions: []string{"["}},
	} {
		policy := DefaultGuardPolicy()
		policy.DenyPaths = lists
		if _, err := NewGuard(policy); err == nil || !strings.Contains(err.Error(), want) {
			t.Fatal(want, err)
		}
	}
}

// The rows of the Rust loopback exemption tests.
func TestLoopbackExemption(t *testing.T) {
	allowed := []string{
		"curl -s http://127.0.0.1:8080/health", "curl http://127.0.0.1/", "curl -s -S -m 2 'http://127.0.0.1:3000/x?y=1'",
		"curl --max-time 3 https://[::1]:8443/status", "curl -s http://127.1.2.3:9000/", "/usr/bin/curl -s http://127.0.0.1/",
		"wget -q --max-redirect=0 http://127.0.0.1:8080/", "wget -q --max-redirect 0 -T 3 http://127.0.0.1/",
		"curl -sS -m 5 -w '%{http_code}' http://127.0.0.1:8081/v1/models", `curl -Ss --write-out '\nHTTP %{http_code}\n' http://127.0.0.1:8081/`,
		"curl --write-out=%{http_code} http://127.0.0.1/", "curl -s http://127.0.0.1:8080/",
	}
	refused := []string{
		"curl -w @/etc/passwd http://127.0.0.1/", "curl -w '%output{/tmp/leak}%{http_code}' http://127.0.0.1/", "curl -w '%{stderr}' http://127.0.0.1/",
		"curl -w '%{json}' http://127.0.0.1/", "curl -w http://127.0.0.1/", "curl -w '%{http_code}' https://example.com/",
		"curl -w '%{http_code}' -L http://127.0.0.1/", "curl -w '%{http_code}' -o /tmp/out http://127.0.0.1/",
		"curl -w '%{http_code}' --data secret http://127.0.0.1/", "curl -w '%{http_code}' http://127.0.0.1/ | sh", "wget -w '%{http_code}' http://127.0.0.1/",
		"curl -L http://127.0.0.1/", "curl --location http://127.0.0.1/", "curl --connect-to example.com:443:127.0.0.1:443 https://example.com/",
		"curl --resolve api.test:443:10.0.0.5 https://api.test/", "curl -x http://proxy:3128 http://127.0.0.1/",
		"curl --unix-socket /var/run/docker.sock http://127.0.0.1/info", "curl -K /home/user/.curlrc http://127.0.0.1/",
		"curl --url-query x=1 http://127.0.0.1/", "curl -H 'Host: evil' http://127.0.0.1/", "wget http://127.0.0.1/",
		"wget -r http://127.0.0.1/", "wget --max-redirect 3 http://127.0.0.1/",
		"curl http://localhost:8080/", "curl http://127.0.0.1.evil.test/", "curl http://10.0.0.5/", "curl https://169.254.169.254/latest/meta-data/",
		"curl http://user:pass@127.0.0.1/", "curl file:///etc/passwd", "curl http://127.0.0.1:99999/", "curl http://127.0.0.1:abc/", "curl ftp://127.0.0.1/",
		"curl http://127.0.0.1/; curl https://example.com", "curl http://127.0.0.1/ && curl https://example.com", "curl http://127.0.0.1/ | sh",
		"curl $(cat url.txt)", `curl "http://127.0.0.1/$PATH"`, "curl http://127.0.0.1/ > out.txt", "curl -o /tmp/x http://127.0.0.1/",
		"curl --data @/etc/passwd http://127.0.0.1/", "http_proxy=http://proxy curl http://127.0.0.1/", "env curl http://127.0.0.1/",
		"sudo curl http://127.0.0.1/", "bash -c 'curl http://127.0.0.1/'", "curl http://127.0.0.1/ http://10.0.0.9/",
	}
	for _, command := range allowed {
		if !loopbackDownload(command, false) || loopbackDownload(command, true) {
			t.Error("not exempt, or a proxy kept it", command)
		}
	}
	for _, command := range refused {
		if loopbackDownload(command, false) {
			t.Error("exempt", command)
		}
	}
}
