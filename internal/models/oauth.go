package models

// Subscription OAuth that is compatible with the pinned Pi behavior. It is not
// a claim of provider approval.

import (
	"bytes"
	"context"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"errors"
	"net/http"
	"net/url"
	"os"
	"slices"
	"strings"
	"syscall"
	"time"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/protocol"
)

type oauthConfig struct {
	authorize, token, clientID, redirect, scope string
}

func oauthConfiguration(kind Kind) (oauthConfig, error) {
	switch kind {
	case Claude:
		return oauthConfig{"https://claude.ai/oauth/authorize", "https://platform.claude.com/v1/oauth/token",
			"9d1c250a-e61b-44d9-88ed-5944d1962f5e", "https://platform.claude.com/oauth/code/callback",
			"org:create_api_key user:profile user:inference user:sessions:claude_code user:mcp_servers user:file_upload"}, nil
	case Codex:
		return oauthConfig{"https://auth.openai.com/oauth/authorize", "https://auth.openai.com/oauth/token",
			"app_EMoamEEZ73f0CkXaXp7hrann", "http://localhost:1455/auth/callback", "openid profile email offline_access"}, nil
	}
	return oauthConfig{}, invalidRequest("this provider uses API keys, not subscription OAuth")
}

func randomToken() string {
	var data [32]byte
	rand.Read(data[:])
	return base64.RawURLEncoding.EncodeToString(data[:])
}

// OAuthFlow is one authorization code login with PKCE.
type OAuthFlow struct {
	kind            Kind
	verifier, state Secret
	url             string
}

// BeginOAuth starts a login.
func BeginOAuth(kind Kind) (*OAuthFlow, error) {
	config, err := oauthConfiguration(kind)
	if err != nil {
		return nil, err
	}
	verifier, state := randomToken(), randomToken()
	challenge := sha256.Sum256([]byte(verifier))
	// The order of the parameters follows the Rust client.
	pairs := [][2]string{{"client_id", config.clientID}, {"response_type", "code"}, {"redirect_uri", config.redirect},
		{"scope", config.scope}, {"code_challenge", base64.RawURLEncoding.EncodeToString(challenge[:])},
		{"code_challenge_method", "S256"}, {"state", state}}
	if kind == Claude {
		pairs = append(pairs, [2]string{"code", "true"})
	} else {
		pairs = append(pairs, [2]string{"id_token_add_organizations", "true"},
			[2]string{"codex_cli_simplified_flow", "true"}, [2]string{"originator", "pi"})
	}
	query := make([]string, len(pairs))
	for i, pair := range pairs {
		query[i] = pair[0] + "=" + url.QueryEscape(pair[1])
	}
	return &OAuthFlow{kind, NewSecret(verifier), NewSecret(state), config.authorize + "?" + strings.Join(query, "&")}, nil
}

// AuthorizationURL is the page that the user opens.
func (f *OAuthFlow) AuthorizationURL() string { return f.url }

// ValidateInput reads a redirect URL or code#state and checks the state.
func (f *OAuthFlow) ValidateInput(input string) (string, error) {
	if len(input) > 16384 {
		return "", invalidRequest("authorization response is too large")
	}
	input = strings.TrimSpace(input)
	var code, state string
	if parsed, err := url.Parse(input); err == nil && parsed.Scheme != "" {
		// The last value of a repeated field wins.
		for name, values := range parsed.Query() {
			switch name {
			case "code":
				code = values[len(values)-1]
			case "state":
				state = values[len(values)-1]
			}
		}
	} else if before, after, ok := strings.Cut(input, "#"); ok {
		code, state = before, after
	} else {
		return "", invalidRequest("paste the full redirect URL or code#state; a bare code is not accepted")
	}
	if code == "" || state != f.state.Expose() {
		return "", invalidRequest("OAuth state mismatch or missing code")
	}
	return code, nil
}

// Exchange trades the code for tokens.
func (f *OAuthFlow) Exchange(ctx context.Context, input string) (Credential, error) {
	if ctx.Err() != nil {
		return Credential{}, ErrCancelled
	}
	code, err := f.ValidateInput(input)
	if err != nil {
		return Credential{}, err
	}
	config, err := oauthConfiguration(f.kind)
	if err != nil {
		return Credential{}, err
	}
	body, err := tokenRequest(ctx, f.kind, config.token, map[string]string{
		"grant_type": "authorization_code", "client_id": config.clientID, "code": code,
		"state": f.state.Expose(), "redirect_uri": config.redirect, "code_verifier": f.verifier.Expose()})
	if err != nil {
		return Credential{}, err
	}
	return parseTokens(f.kind, body, nil)
}

func tokenRequest(ctx context.Context, kind Kind, endpoint string, fields map[string]string) (result value, failure error) {
	var body []byte
	contentType := "application/json"
	if kind == Claude {
		body = mustEncode(fields)
	} else {
		form := url.Values{}
		for name, text := range fields {
			form.Set(name, text)
		}
		body, contentType = []byte(form.Encode()), "application/x-www-form-urlencoded"
	}
	transport := ProviderError("OAuth transport failed; sensitive request details omitted")
	request, err := http.NewRequestWithContext(ctx, http.MethodPost, endpoint, bytes.NewReader(body))
	if err != nil {
		return value{}, transport
	}
	request.Header.Set("Content-Type", contentType)
	request.Header.Set("Accept", "*/*")
	request.Header.Set("User-Agent", "")
	response, err := boundedClient(30*time.Second, nil).Do(request)
	if err != nil {
		if ctx.Err() != nil {
			return value{}, ErrCancelled
		}
		return value{}, ProviderError("OAuth transport failed" + transportCause(err))
	}
	defer closeResponse(response.Body, &failure, ProviderError("OAuth response transport failed"))
	if response.StatusCode < 200 || response.StatusCode > 299 {
		secrets := make([]Secret, 0, len(fields))
		for _, name := range []string{"code", "refresh_token", "code_verifier", "state"} {
			secrets = append(secrets, NewSecret(fields[name]))
		}
		return value{}, ProviderError("OAuth service rejected request: " + responseError(response, secrets...))
	}
	data, err := readBounded(ctx, response, 64<<10)
	switch err {
	case nil:
	case errBodyTooLarge:
		return value{}, ProviderError("OAuth response exceeds size limit")
	case errBodyRead:
		return value{}, ProviderError("OAuth response transport failed")
	default:
		return value{}, err
	}
	parsed, err := parseValue(data)
	if err != nil {
		return value{}, ProviderError("invalid OAuth JSON; sensitive payload omitted")
	}
	return parsed, nil
}

func previousOAuth(previous *Credential) OAuthCredential {
	if previous != nil && previous.OAuth != nil {
		return *previous.OAuth
	}
	return OAuthCredential{}
}

func headerSafe(text string) bool { return !strings.ContainsAny(text, "\r\n\x00") }

func parseTokens(kind Kind, v value, previous *Credential) (Credential, error) {
	old := previousOAuth(previous)
	access := v.get("access_token").text()
	if access == "" {
		return Credential{}, ProviderError("OAuth response has no access token")
	}
	refresh := v.get("refresh_token").text()
	if refresh == "" {
		refresh = old.Refresh.Expose()
	}
	if refresh == "" {
		return Credential{}, ProviderError("OAuth response has no refresh token")
	}
	ttl := v.get("expires_in").number()
	if ttl == 0 {
		return Credential{}, ProviderError("OAuth response has no valid expiry")
	}
	orgID := old.OrgID
	for _, key := range []string{"org_id", "orgId", "orgID"} {
		if text, ok := v.get(key).str(); ok {
			if text != "" && len(text) <= 256 && headerSafe(text) {
				orgID = &text
			}
			break
		}
	}
	var accountID *string
	if kind == Codex {
		parts := strings.Split(access, ".")
		if len(parts) < 2 {
			return Credential{}, ProviderError("Codex access token lacks account claims")
		}
		invalid := ProviderError("invalid Codex account claims")
		data, err := base64.RawURLEncoding.Strict().DecodeString(parts[1])
		if err != nil || strings.ContainsAny(parts[1], "\r\n") {
			return Credential{}, invalid
		}
		claims, err := parseValue(data)
		if err != nil {
			return Credential{}, invalid
		}
		id := claims.get("https://api.openai.com/auth", "chatgpt_account_id").text()
		if id == "" {
			return Credential{}, ProviderError("Codex account id is missing")
		}
		accountID = &id
	}
	return Credential{OAuth: &OAuthCredential{NewSecret(access), NewSecret(refresh),
		addSaturated(Now(), subtract(ttl, 60)), accountID, orgID}}, nil
}

// SubscriptionProvider uses the stored login of a subscription route. Set the
// exported fields before the first request.
type SubscriptionProvider struct {
	kind      Kind
	modelID   string
	store     CredentialStore
	endpoint  string
	retries   int
	reasoning *ReasoningEffort
	routing   *CacheRoute

	// PiCompatibility selects the Pi transport with the same login.
	PiCompatibility bool
	// Rotation permits a switch to another account of the same route.
	Rotation bool

	disableReasoning bool
	tokenEndpoint    string
}

// NewSubscriptionProvider returns a provider of a subscription route.
func NewSubscriptionProvider(kind Kind, modelID string, store CredentialStore, endpoint string) (*SubscriptionProvider, error) {
	config, err := oauthConfiguration(kind)
	if err != nil {
		return nil, err
	}
	return &SubscriptionProvider{kind: kind, modelID: modelID, store: store, endpoint: endpoint,
		routing: &CacheRoute{}, tokenEndpoint: config.token}, nil
}

func (s *SubscriptionProvider) base(token Secret, accountID string) (*HTTPProvider, error) {
	return NewHTTPProvider(s.kind, s.modelID, token, s.endpoint, accountID)
}

// SetReasoning selects a level of the route.
func (s *SubscriptionProvider) SetReasoning(effort *ReasoningEffort) error {
	p, err := s.base(Secret{}, "capability-check")
	if err != nil {
		return err
	}
	if err := p.SetReasoning(effort); err != nil {
		return err
	}
	s.reasoning = effort
	return nil
}

// SetRetries sets the retry budget.
func (s *SubscriptionProvider) SetRetries(retries int) error {
	if retries < 0 || retries > 2 {
		return invalidRequest("provider retries must be between 0 and 2")
	}
	s.retries = retries
	return nil
}

// Model implements Provider.
func (s *SubscriptionProvider) Model() ModelInfo {
	info := ModelInfo{ID: s.modelID, ContextTokens: 128_000, OutputTokens: 4096, Tools: true}
	if limits, ok := ModelLimits(s.kind, s.modelID); ok {
		info.ContextTokens, info.OutputTokens = limits.ContextTokens, limits.OutputTokens
	}
	return info
}

// SupportsImages implements Provider.
func (s *SubscriptionProvider) SupportsImages() bool {
	return routeSupportsImages(s.kind, usesResponses(s.kind, s.modelID, s.endpoint))
}

// WithoutReasoning implements Provider.
func (s *SubscriptionProvider) WithoutReasoning() Provider {
	copied := *s
	copied.disableReasoning = true
	return &copied
}

var errRefreshLock = ProviderError("subscription refresh lock unavailable")

// refreshLock serializes refreshes between provider instances and processes.
func (s *SubscriptionProvider) refreshLock(ctx context.Context) (*os.File, error) {
	// The read creates the private store directory.
	if _, err := s.store.Snapshot(); err != nil {
		return nil, err
	}
	name := strings.TrimSuffix(s.store.Path, ".json") + "." + s.kind.CredentialID() + ".refresh"
	file, err := os.OpenFile(name, os.O_CREATE|os.O_RDWR|syscall.O_NOFOLLOW, 0o600)
	if err != nil {
		return nil, &Error{Kind: IO, Err: err}
	}
	deadline := time.Now().Add(35 * time.Second)
	for {
		err := syscall.Flock(int(file.Fd()), syscall.LOCK_EX|syscall.LOCK_NB)
		if err == nil {
			return file, nil
		}
		if !errors.Is(err, syscall.EWOULDBLOCK) || time.Now().After(deadline) {
			cleanup.Close(file)
			return nil, errRefreshLock
		}
		select {
		case <-ctx.Done():
			cleanup.Close(file)
			return nil, ErrCancelled
		case <-time.After(50 * time.Millisecond):
		}
	}
}

// Credentials returns the credential of one account and refreshes an expired
// token. The write binds to the identity that this call read.
func (s *SubscriptionProvider) Credentials(ctx context.Context, accountID string) (Credential, error) {
	var none Credential
	lock, err := s.refreshLock(ctx)
	if err != nil {
		return none, err
	}
	defer cleanup.Close(lock)
	snapshot, err := s.store.Snapshot()
	if err != nil {
		return none, err
	}
	provider := s.kind.CredentialID()
	accounts := snapshot.Accounts(provider)
	i := slices.IndexFunc(accounts, func(a Account) bool { return a.ID == accountID })
	if i < 0 {
		return none, invalidRequest("selected account was removed; choose another account")
	}
	previous := accounts[i].Credential
	if previous.OAuth == nil {
		return none, invalidRequest("subscription entry contains the wrong credential type")
	}
	if previous.OAuth.ExpiresAt > Now() {
		return previous, nil
	}
	config, err := oauthConfiguration(s.kind)
	if err != nil {
		return none, err
	}
	body, err := tokenRequest(ctx, s.kind, s.tokenEndpoint, map[string]string{"grant_type": "refresh_token",
		"client_id": config.clientID, "refresh_token": previous.OAuth.Refresh.Expose()})
	if err != nil {
		return none, err
	}
	updated, err := parseTokens(s.kind, body, &previous)
	if err != nil {
		return none, err
	}
	return s.store.ReplaceRefreshed(provider, accountID, previous.Identity(), updated)
}

// Stream implements Provider.
func (s *SubscriptionProvider) Stream(ctx context.Context, request Request, events chan<- Event) (Reply, error) {
	provider := s.kind.CredentialID()
	now := Now()
	snapshot, err := s.store.Snapshot()
	if err != nil {
		return Reply{}, err
	}
	account, ok := snapshot.Active(provider, now)
	if !ok {
		if len(snapshot.Accounts(provider)) > 0 {
			return Reply{}, ErrQuota
		}
		return Reply{}, invalidRequest("subscription login is required; API-key fallback is disabled")
	}
	// Rotation never crosses a provider or a billing route.
	attempts := 1
	if s.Rotation {
		attempts = max(len(snapshot.Accounts(provider)), 1)
	}
	// The last rejection explains the exhausted quota.
	var rejected error = ErrQuota
	for range attempts {
		_ = s.store.Touch(provider, account.ID, now)
		reply, err := s.attempt(ctx, account.ID, request, events)
		var failure *Error
		if !s.Rotation || !errors.As(err, &failure) || failure.Kind != Quota {
			return reply, err
		}
		rejected = err
		if err := s.store.MarkQuota(provider, account.ID, now); err != nil {
			return Reply{}, err
		}
		if snapshot, err = s.store.Snapshot(); err != nil {
			return Reply{}, err
		}
		next, ok := snapshot.NextUsable(provider, account.ID, now)
		if !ok {
			return Reply{}, rejected
		}
		_ = Send(ctx, events, ActivityEvent{protocol.SwitchingAccount})
		account = next
	}
	return Reply{}, rejected
}

func (s *SubscriptionProvider) attempt(ctx context.Context, accountID string, request Request, events chan<- Event) (Reply, error) {
	credential, err := s.Credentials(ctx, accountID)
	if err != nil {
		return Reply{}, err
	}
	oauth := credential.OAuth
	if oauth == nil {
		return Reply{}, invalidRequest("expected subscription credentials")
	}
	account := ""
	if oauth.AccountID != nil {
		account = *oauth.AccountID
	}
	p, err := s.base(oauth.Access, account)
	if err != nil {
		return Reply{}, err
	}
	if oauth.OrgID != nil {
		p.OrgID = *oauth.OrgID
	}
	p.CacheRouting, p.PiCompatibility = s.routing, s.PiCompatibility
	if err := p.SetRetries(s.retries); err != nil {
		return Reply{}, err
	}
	if s.disableReasoning {
		return p.WithoutReasoning().Stream(ctx, request, events)
	}
	if err := p.SetReasoning(s.reasoning); err != nil {
		return Reply{}, err
	}
	return p.Stream(ctx, request, events)
}
