package models

// OpenCode Console device-code login. It has no terminal or server code.

import (
	"bytes"
	"context"
	"net/http"
	"net/url"
	"os"
	"slices"
	"strconv"
	"strings"
	"time"
	"unicode"
)

// Device login constants.
const (
	OpenCodeConsoleURL    = "https://opencode.ai/console"
	openCodeClientID      = "opencode-cli"
	deviceCodeGrant       = "urn:ietf:params:oauth:grant-type:device_code"
	deviceCodePath        = "/auth/device/code"
	deviceTokenPath       = "/auth/device/token"
	userPath              = "/api/user"
	orgsPath              = "/api/orgs"
	maxDeviceBytes        = 64 << 10
	maxDeviceCodeLifetime = 900 * time.Second
	maxPollInterval       = time.Minute
	minPollInterval       = time.Second
	// A longer token lifetime is implausible, so it is refused.
	maxTokenLifetime        = 30 * 24 * 60 * 60
	expirySkew              = 60
	maxDeviceSecretChars    = 16_384
	maxUserCodeChars        = 256
	maxAccountIDChars       = 256
	maxVerificationURLChars = 2_048
	maxOrgs                 = 64
	maxOrgNameChars         = 256
)

// DeviceAuthorization is a pending device login. The device code is a secret.
type DeviceAuthorization struct {
	deviceCode Secret
	// UserCode and VerificationURL are for display.
	UserCode        string
	VerificationURL string
	ExpiresIn       time.Duration
	Interval        time.Duration
}

// String hides the codes.
func (DeviceAuthorization) String() string { return "[REDACTED]" }

func (d *DeviceAuthorization) slowDown() { d.Interval = min(d.Interval+5*time.Second, maxPollInterval) }

// DeviceState is the answer of one poll.
type DeviceState uint8

// Poll answers.
const (
	DevicePending DeviceState = iota
	DeviceSlowDown
	DeviceAuthorized
	DeviceExpired
	DeviceDenied
)

// DevicePoll is one token endpoint answer. Credential is set when authorized.
type DevicePoll struct {
	State      DeviceState
	Credential Credential
}

// DeviceFlow is the device login of one Console server.
type DeviceFlow struct{ server *url.URL }

// NewDeviceFlow returns the flow of a route that has device login. The
// environment can name another server.
func NewDeviceFlow(kind Kind) (DeviceFlow, error) {
	if !kind.SupportsDeviceLogin() {
		return DeviceFlow{}, invalidRequest("this provider does not support OpenCode Console device login")
	}
	for _, name := range []string{"SPORE_OPENCODE_CONSOLE_URL", "OPENCODE_CONSOLE_URL"} {
		if server := os.Getenv(name); server != "" {
			return DeviceFlowFor(server)
		}
	}
	return DeviceFlowFor(OpenCodeConsoleURL)
}

// DeviceFlowFor checks the server URL like a provider endpoint.
func DeviceFlowFor(server string) (DeviceFlow, error) {
	parsed, err := url.Parse(server)
	if err != nil || parsed.Scheme == "" || parsed.Host == "" {
		return DeviceFlow{}, invalidRequest("invalid OpenCode Console server URL")
	}
	if err := CheckEndpoint(parsed); err != nil {
		return DeviceFlow{}, err
	}
	if parsed.Fragment != "" || strings.HasSuffix(server, "#") {
		return DeviceFlow{}, invalidRequest("OpenCode Console server URL must not contain a fragment")
	}
	return DeviceFlow{parsed}, nil
}

func (f DeviceFlow) request(ctx context.Context, method, path string, body []byte, token Secret) (status int, data []byte, failure error) {
	if ctx.Err() != nil {
		return 0, nil, ErrCancelled
	}
	failed := ProviderError("OpenCode Console transport failed; request details omitted")
	target := *f.server
	target.RawPath = trimmedPath(f.server) + path
	var err error
	if target.Path, err = url.PathUnescape(target.RawPath); err != nil {
		return 0, nil, failed
	}
	request, err := http.NewRequestWithContext(ctx, method, target.String(), bytes.NewReader(body))
	if err != nil {
		return 0, nil, failed
	}
	request.Header.Set("Accept", "application/json")
	request.Header.Set("User-Agent", "")
	if method == http.MethodPost {
		request.Header.Set("Content-Type", "application/json")
	} else {
		request.Header.Set("Authorization", "Bearer "+token.Expose())
	}
	response, err := boundedClient(30*time.Second, nil).Do(request)
	if err != nil {
		if ctx.Err() != nil {
			return 0, nil, ErrCancelled
		}
		return 0, nil, ProviderError("OpenCode Console transport failed" + transportCause(err))
	}
	defer closeResponse(response.Body, &failure, ProviderError("OpenCode Console response transport failed"))
	data, err = readBounded(ctx, response, maxDeviceBytes)
	switch err {
	case errBodyTooLarge:
		err = ProviderError("OpenCode Console response exceeds the size limit")
	case errBodyRead:
		err = ProviderError("OpenCode Console response transport failed")
	}
	return response.StatusCode, data, err
}

func (f DeviceFlow) post(ctx context.Context, path string, fields map[string]any) (int, []byte, error) {
	return f.request(ctx, http.MethodPost, path, mustEncode(fields), Secret{})
}

func success(status int) bool { return status >= 200 && status < 300 }

// deviceStatus shows the rejection. It masks what the request sent.
func deviceStatus(status int, body []byte, sent ...Secret) error {
	return ProviderError("OpenCode Console OAuth request failed: HTTP " + strconv.Itoa(status) + errorDetail(body, sent...))
}

// Start requests a device and user code.
func (f DeviceFlow) Start(ctx context.Context) (DeviceAuthorization, error) {
	status, body, err := f.post(ctx, deviceCodePath, map[string]any{"client_id": openCodeClientID, "supports_org_scope": true})
	if err != nil {
		return DeviceAuthorization{}, err
	}
	if !success(status) {
		return DeviceAuthorization{}, deviceStatus(status, body)
	}
	return parseDeviceCode(body, f.server)
}

// Poll asks once. A slow_down answer adds five seconds to the interval.
func (f DeviceFlow) Poll(ctx context.Context, authorization *DeviceAuthorization) (DevicePoll, error) {
	status, body, err := f.post(ctx, deviceTokenPath, map[string]any{
		"grant_type": deviceCodeGrant, "device_code": authorization.deviceCode.Expose(), "client_id": openCodeClientID})
	if err != nil {
		return DevicePoll{}, err
	}
	// An error page is not a token reply, so it is shown.
	if _, invalid := parseValue(body); invalid != nil && !success(status) {
		return DevicePoll{}, deviceStatus(status, body, authorization.deviceCode)
	}
	result, err := parseDeviceToken(body, authorization.deviceCode)
	if err != nil {
		return DevicePoll{}, err
	}
	switch result.State {
	case DeviceSlowDown:
		authorization.slowDown()
	case DeviceAuthorized:
		if !success(status) {
			// The body holds new tokens here, so it is not shown.
			return DevicePoll{}, deviceStatus(status, nil)
		}
		result.Credential, err = f.scope(ctx, result.Credential)
	}
	return result, err
}

var errDeviceExpired = ProviderError("OpenCode device code expired; restart the login")

// Login polls until the provider answers or the code expires.
func (f DeviceFlow) Login(ctx context.Context) (Credential, error) {
	authorization, err := f.Start(ctx)
	if err != nil {
		return Credential{}, err
	}
	return f.Wait(ctx, authorization)
}

// Wait polls a started login.
func (f DeviceFlow) Wait(ctx context.Context, authorization DeviceAuthorization) (Credential, error) {
	deadline := time.Now().Add(authorization.ExpiresIn)
	for {
		if ctx.Err() != nil {
			return Credential{}, ErrCancelled
		}
		if !time.Now().Before(deadline) {
			return Credential{}, errDeviceExpired
		}
		poll, err := f.Poll(ctx, &authorization)
		switch {
		case err != nil:
			return Credential{}, err
		case poll.State == DeviceAuthorized:
			return poll.Credential, nil
		case poll.State == DeviceExpired:
			return Credential{}, errDeviceExpired
		case poll.State == DeviceDenied:
			return Credential{}, ProviderError("OpenCode device authorization was denied")
		}
		delay := min(authorization.Interval, time.Until(deadline))
		if delay <= 0 {
			return Credential{}, errDeviceExpired
		}
		select {
		case <-ctx.Done():
			return Credential{}, ErrCancelled
		case <-time.After(delay):
		}
	}
}

var errRefreshRejected = ProviderError("OpenCode token refresh was rejected")

// Refresh renews a login. An answer without a new refresh token keeps the old.
func (f DeviceFlow) Refresh(ctx context.Context, previous Credential) (Credential, error) {
	var none Credential
	if previous.OAuth == nil {
		return none, invalidRequest("OpenCode Go refresh requires OAuth credentials")
	}
	status, body, err := f.post(ctx, deviceTokenPath, map[string]any{
		"grant_type": "refresh_token", "refresh_token": previous.OAuth.Refresh.Expose(), "client_id": openCodeClientID})
	if err != nil {
		return none, err
	}
	if !success(status) {
		return none, deviceStatus(status, body, previous.OAuth.Refresh)
	}
	v, err := deviceJSON(body, "OpenCode refresh response")
	if err != nil {
		return none, err
	}
	if v.has("error") {
		return none, ProviderError(errRefreshRejected.Message + errorDetail(body, previous.OAuth.Refresh))
	}
	requested, err := responseOrgID(v)
	if err != nil {
		return none, err
	}
	updated, err := parseDeviceCredential(v, &previous)
	if err != nil {
		return none, err
	}
	// Check a changed organization before it is stored.
	if old := previous.OAuth.OrgID; requested != "" && (old == nil || *old != requested) {
		orgs, err := f.orgs(ctx, updated.OAuth.Access)
		if err != nil {
			return none, err
		}
		if !slices.Contains(orgs, requested) {
			return none, errOrgNotAvailable
		}
		updated.OAuth.OrgID = &requested
	}
	return updated, nil
}

// scope resolves the account and the organization of a new login.
func (f DeviceFlow) scope(ctx context.Context, credential Credential) (Credential, error) {
	access := credential.OAuth.Access
	accountID, err := f.accountID(ctx, access)
	if err != nil {
		return Credential{}, err
	}
	orgs, err := f.orgs(ctx, access)
	if err != nil {
		return Credential{}, err
	}
	orgID, err := selectOrg(credential.OAuth.OrgID, orgs)
	if err != nil {
		return Credential{}, err
	}
	credential.OAuth.AccountID, credential.OAuth.OrgID = &accountID, &orgID
	return credential, nil
}

func (f DeviceFlow) get(ctx context.Context, path string, access Secret) ([]byte, error) {
	status, body, err := f.request(ctx, http.MethodGet, path, nil, access)
	if err != nil {
		return nil, err
	}
	if !success(status) {
		return nil, deviceStatus(status, body, access)
	}
	return body, nil
}

func boundedAccountID(id string) bool { return len(id) <= maxAccountIDChars && headerSafe(id) }

func (f DeviceFlow) accountID(ctx context.Context, access Secret) (string, error) {
	body, err := f.get(ctx, userPath, access)
	if err != nil {
		return "", err
	}
	v, err := deviceJSON(body, "OpenCode user response")
	if err != nil {
		return "", err
	}
	// The live API returns the user flat. Some proxies wrap it.
	id := v.get("id").text()
	if id == "" {
		id = v.get("user", "id").text()
	}
	if id == "" {
		return "", ProviderError("OpenCode user response has no account id")
	}
	if !boundedAccountID(id) {
		return "", ProviderError("OpenCode user response account id is invalid")
	}
	return id, nil
}

// orgs returns the organization ids of the account without repeats.
func (f DeviceFlow) orgs(ctx context.Context, access Secret) ([]string, error) {
	body, err := f.get(ctx, orgsPath, access)
	if err != nil {
		return nil, err
	}
	v, err := deviceJSON(body, "OpenCode organizations response")
	if err != nil {
		return nil, err
	}
	list, ok := v.get("orgs").array()
	if !ok {
		list, ok = v.array()
	}
	if !ok {
		return nil, ProviderError("OpenCode organizations response has no organization list")
	}
	if len(list) > maxOrgs {
		return nil, ProviderError("OpenCode organizations response has too many organizations")
	}
	var ids []string
	for _, entry := range list {
		id := entry.get("id").text()
		if id == "" {
			return nil, ProviderError("OpenCode organization is missing an id")
		}
		if !boundedAccountID(id) {
			return nil, ProviderError("OpenCode organization id is invalid")
		}
		if name := entry.get("name").text(); len(name) > maxOrgNameChars || !headerSafe(name) {
			return nil, ProviderError("OpenCode organization name is invalid")
		}
		if !slices.Contains(ids, id) {
			ids = append(ids, id)
		}
	}
	return ids, nil
}

var errOrgNotAvailable = ProviderError("OpenCode authorization is scoped to an organization that is not available to this account; re-run login")

func selectOrg(requested *string, orgs []string) (string, error) {
	switch {
	case requested != nil && slices.Contains(orgs, *requested):
		return *requested, nil
	case requested != nil:
		return "", errOrgNotAvailable
	case len(orgs) == 1:
		return orgs[0], nil
	case len(orgs) == 0:
		return "", ProviderError("OpenCode account has no organizations; OpenCode Go requires an organization")
	}
	return "", ProviderError("OpenCode account belongs to multiple organizations and the authorization was not scoped to one; re-run login")
}

func deviceJSON(body []byte, context string) (value, error) {
	v, err := parseValue(body)
	if err != nil {
		return value{}, ProviderError(context + " is invalid JSON; payload omitted")
	}
	return v, nil
}

func deviceString(v value, field string, limit int) (string, error) {
	text := v.get(field).text()
	if text == "" {
		return "", ProviderError("OpenCode response has no " + field)
	}
	if len(text) > limit || !headerSafe(text) {
		return "", ProviderError("OpenCode response " + field + " is invalid")
	}
	return text, nil
}

func parseDeviceCode(body []byte, base *url.URL) (DeviceAuthorization, error) {
	var none DeviceAuthorization
	v, err := deviceJSON(body, "OpenCode device code response")
	if err != nil {
		return none, err
	}
	deviceCode, err := deviceString(v, "device_code", maxDeviceSecretChars)
	if err != nil {
		return none, err
	}
	userCode, err := deviceString(v, "user_code", maxUserCodeChars)
	if err != nil {
		return none, err
	}
	target, err := verificationURL(v, userCode, base)
	if err != nil {
		return none, err
	}
	seconds := v.get("expires_in").number()
	if seconds == 0 {
		return none, ProviderError("OpenCode device code response has no valid expiry")
	}
	interval := 5 * time.Second
	if n := v.get("interval").number(); n > 0 {
		if n > 60 {
			interval = maxPollInterval
		} else {
			interval = max(time.Duration(n)*time.Second, minPollInterval)
		}
	}
	lifetime := maxDeviceCodeLifetime
	if seconds <= 900 {
		lifetime = time.Duration(seconds) * time.Second
	}
	return DeviceAuthorization{NewSecret(deviceCode), userCode, target, lifetime, interval}, nil
}

func parseDeviceToken(body []byte, sent ...Secret) (DevicePoll, error) {
	v, err := deviceJSON(body, "OpenCode device token response")
	if err != nil {
		return DevicePoll{}, err
	}
	if code, ok := v.get("error").str(); ok {
		states := map[string]DeviceState{"authorization_pending": DevicePending, "slow_down": DeviceSlowDown,
			"expired_token": DeviceExpired, "access_denied": DeviceDenied}
		state, known := states[code]
		if !known {
			return DevicePoll{}, ProviderError("OpenCode device authorization failed" + errorDetail(body, sent...))
		}
		return DevicePoll{State: state}, nil
	}
	credential, err := parseDeviceCredential(v, nil)
	return DevicePoll{DeviceAuthorized, credential}, err
}

func parseDeviceCredential(v value, previous *Credential) (Credential, error) {
	var none Credential
	if _, ok := v.object(); !ok {
		return none, ProviderError("OpenCode OAuth response is not a JSON object")
	}
	access, err := deviceString(v, "access_token", maxDeviceSecretChars)
	if err != nil {
		return none, err
	}
	old := previousOAuth(previous)
	refresh := v.get("refresh_token").text()
	if refresh == "" {
		refresh = old.Refresh.Expose()
	}
	if refresh == "" {
		return none, ProviderError("OpenCode OAuth response has no refresh token")
	}
	if len(refresh) > maxDeviceSecretChars {
		return none, ProviderError("OpenCode OAuth refresh token is too large")
	}
	seconds := v.get("expires_in").number()
	if seconds == 0 {
		return none, ProviderError("OpenCode OAuth response has no valid expiry")
	}
	if seconds > maxTokenLifetime {
		return none, ProviderError("OpenCode OAuth response expiry exceeds the limit")
	}
	accountID := old.AccountID
	id, ok := v.get("accountId").str()
	if !ok {
		id = v.get("account_id").text()
	}
	if id != "" {
		if !boundedAccountID(id) {
			return none, ProviderError("OpenCode response account id is invalid")
		}
		accountID = &id
	}
	orgID := old.OrgID
	if requested, err := responseOrgID(v); err == nil && requested != "" {
		orgID = &requested
	}
	return Credential{OAuth: &OAuthCredential{NewSecret(access), NewSecret(refresh),
		addSaturated(Now(), subtract(seconds, expirySkew)), accountID, orgID}}, nil
}

// responseOrgID returns the organization in a token answer, or "". An invalid
// value is an error, so a moved scope cannot be missed.
func responseOrgID(v value) (string, error) {
	for _, key := range []string{"org_id", "orgId", "orgID"} {
		if !v.has(key) {
			continue
		}
		id := v.get(key).text()
		if id == "" || !boundedAccountID(id) {
			return "", ProviderError("OpenCode OAuth response organization id is invalid")
		}
		return id, nil
	}
	return "", nil
}

var errDisplayURL = ProviderError("OpenCode response verification URL is invalid")

// verificationURL prefers the complete URL and adds the user code when the URL
// has none.
func verificationURL(v value, userCode string, base *url.URL) (string, error) {
	var first error
	for _, field := range []string{"verification_uri_complete", "verification_uri", "verification_url"} {
		candidate := v.get(field).text()
		if candidate == "" {
			continue
		}
		target, err := displayURL(candidate, base)
		if err != nil {
			if first == nil {
				first = err
			}
			continue
		}
		query := target.Query()
		if !query.Has("user_code") && !query.Has("code") {
			pair := "user_code=" + url.QueryEscape(userCode)
			if target.RawQuery == "" {
				target.RawQuery = pair
			} else {
				target.RawQuery += "&" + pair
			}
		}
		return target.String(), nil
	}
	if first == nil {
		first = ProviderError("OpenCode response has no verification URL")
	}
	return "", first
}

func displayURL(text string, base *url.URL) (*url.URL, error) {
	if len(text) > maxVerificationURLChars ||
		strings.ContainsFunc(text, func(r rune) bool { return unicode.IsControl(r) || unicode.IsSpace(r) }) {
		return nil, errDisplayURL
	}
	reference, err := url.Parse(text)
	if err != nil {
		return nil, errDisplayURL
	}
	target := base.ResolveReference(reference)
	switch {
	case len(target.String()) > maxVerificationURLChars:
		return nil, errDisplayURL
	case target.Scheme != "https" && target.Scheme != "http":
		return nil, ProviderError("OpenCode response verification URL must use HTTP or HTTPS")
	case target.Host == "":
		return nil, errDisplayURL
	case target.User != nil:
		return nil, ProviderError("OpenCode response verification URL must not contain credentials")
	}
	return target, nil
}
