package policy

import "testing"

func TestPublicBundleIsReadable(t *testing.T) {
	bundle := "/w/venv/lib/site-packages/certifi/cacert.pem"
	m, err := NewDenyMatcher(DefaultDenyPaths(), "/home/u")
	if err != nil {
		t.Fatal(err)
	}
	if denial, denied := m.Check(bundle, Read); denied || !m.Opens(bundle) {
		t.Fatal(denial)
	}
	for _, path := range []string{"/w/key.pem", "/w/cacert.pem", "/w/certifi/other.pem", "/home/u/.aws/certifi/cacert.pem"} {
		if _, denied := m.Check(path, Read); !denied || m.Opens(path) {
			t.Error("readable:", path)
		}
	}
	// A rule of the user still hides it.
	rules := DefaultDenyPaths()
	rules.DenyRead = append(rules.DenyRead, "/w/**")
	if m, err = NewDenyMatcher(rules, "/home/u"); err != nil {
		t.Fatal(err)
	}
	if _, denied := m.Check(bundle, Read); !denied || m.Opens(bundle) {
		t.Fatal("a user rule was lifted")
	}
}
