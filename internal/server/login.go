package server

import (
	"context"
	"errors"
	"path/filepath"
	"slices"
	"strings"
	"time"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/protocol"
)

const (
	loginLifetime = 10 * time.Minute
	noLogin       = "no pending login; run /login again"
)

var errLoginCancelled = errors.New("login cancelled")

// pendingLogin is a login that waits for the user.
type pendingLogin struct {
	kind     models.Kind
	flow     *models.OAuthFlow
	callback *models.CallbackListener
	endpoint string // compatible endpoints ask for the name, URL and then the key
	named    bool
	started  time.Time
}

func (p *pendingLogin) close() {
	if p != nil && p.callback != nil {
		p.callback.Close()
		p.callback = nil
	}
}

// loginApply finishes network work on the request loop, which owns the session.
type loginApply func() (map[string]any, error)

type loginResult struct {
	apply loginApply
	err   error
}

// authentication is the one login step that runs in the background.
type authentication struct {
	cancel    context.CancelFunc
	cancelled bool
	id        string // request to answer
	attempt   string // or login to notify
	start     bool
	callback  *models.Callback
	done      chan loginResult
}

// loginState holds the login across requests.
type loginState struct {
	pending *pendingLogin
	auth    *authentication
	id      string // the request that started a login that is still open
	// poll continues a device login after its challenge is sent.
	poll func(context.Context) (loginApply, error)
}

func (s *Server) authDone() chan loginResult {
	if s.login.auth == nil {
		return nil
	}
	return s.login.auth.done
}

func (s *Server) callbacks() <-chan models.Callback {
	p := s.login.pending
	if p == nil || p.callback == nil || s.login.auth != nil || s.login.id == "" {
		return nil
	}
	return p.callback.Callbacks
}

func (s *Server) loginActive() bool { return s.login.auth != nil || s.login.id != "" }

// loginBlocks refuses commands that cannot run beside a login.
func (s *Server) loginBlocks(method string) error {
	if s.login.id != "" && slices.Contains([]string{"prompt", "btw", "request", "exec", "goal_resume", "delete_session"}, method) {
		return errors.New("finish or cancel login before starting a turn")
	}
	if s.login.id != "" && (method == "branch_session" || method == "rewind_session") {
		return errors.New("cancel or finish the active turn or login before branching or rewinding")
	}
	if s.login.auth != nil && !slices.Contains([]string{"cancel", "login_cancel", "state", "shutdown", "goal_status",
		"goal_set", "goal_clear", "set_approval_policy", "approval_profile"}, method) {
		return errors.New("login is in progress; cancel or wait")
	}
	return nil
}

// startAuth runs one login step. The reply follows when it ends.
func (s *Server) startAuth(ctx context.Context, auth authentication, work func(context.Context) (loginApply, error)) {
	ctx, auth.cancel = context.WithCancel(ctx)
	auth.done = make(chan loginResult, 1)
	s.login.auth = &auth
	s.lookups.Add(1)
	go func() {
		defer s.lookups.Done()
		result := loginResult{}
		defer func() {
			if recover() != nil {
				result.err = errors.New("task panicked")
			}
			auth.done <- result
		}()
		result.apply, result.err = work(ctx)
	}()
}

// cancelLogin drops the open login. A running step still answers.
func (s *Server) cancelLogin() {
	if auth := s.login.auth; auth != nil {
		auth.cancelled = true
		auth.cancel()
	}
	s.login.pending.close()
	s.login.pending, s.login.id = nil, ""
}

func (s *Server) loginNotice(attempt, status, message string) error {
	data, err := protocol.Encode(map[string]any{"jsonrpc": "2.0", "method": "login",
		"params": map[string]any{"login_id": attempt, "status": status, "message": message}})
	if err != nil {
		return err
	}
	return s.send(append(data, '\n'))
}

// finishCallback completes a browser login that reached the local listener.
func (s *Server) finishCallback(ctx context.Context, callback models.Callback, open bool) error {
	attempt := s.login.id
	if !open {
		s.login.pending.close()
		return s.loginNotice(attempt, "manual", "Automatic callback stopped. Paste the redirect URL or restart /login.")
	}
	if err := s.loginNotice(attempt, "completing", "Completing browser login…"); err != nil {
		return err
	}
	auth := authentication{attempt: attempt, callback: &callback}
	if callback.Err != nil {
		s.login.pending.close()
		s.login.pending = nil
		s.startAuth(ctx, auth, func(context.Context) (loginApply, error) { return nil, callback.Err })
		return nil
	}
	work, err := s.completeLogin(callback.Input.Expose())
	if err != nil {
		work = func(context.Context) (loginApply, error) { return nil, err }
	}
	s.startAuth(ctx, auth, work)
	return nil
}

// finishAuth applies one finished step and answers the client.
func (s *Server) finishAuth(ctx context.Context, result loginResult) error {
	auth := s.login.auth
	s.login.auth, s.login.id = nil, ""
	auth.cancel()
	var value map[string]any
	err := result.err
	if auth.cancelled {
		err = errLoginCancelled
	} else if err == nil {
		value, err = result.apply()
	}
	if auth.callback != nil {
		auth.callback.Reply(err == nil)
	}
	s.updateSnapshot()
	var accounts []protocol.AccountSummary
	if listed, listError := harness.ListAccountSummaries(s.stateDir(), nil); listError == nil {
		accounts = listed
		s.snapshot["accounts"] = listed
	}
	var failure error
	switch {
	case auth.id != "" && err != nil:
		failure = s.sendError(&auth.id, -32000, err.Error())
	case auth.id != "":
		failure = s.sendResult(auth.id, value)
	case err != nil:
		failure = s.loginNotice(auth.attempt, "failed", err.Error())
	default:
		message, _ := value["message"].(string)
		failure = s.loginNotice(auth.attempt, "success", message)
	}
	if failure != nil || err != nil {
		return failure
	}
	if !auth.start {
		return s.emitCore(nil, protocol.AccountsStateEvent{Accounts: accounts})
	}
	// The challenge is visible now. Poll without blocking the request loop.
	if value["method"] == "device" {
		s.login.id = auth.id
		poll := s.login.poll
		s.login.poll = nil
		s.startAuth(ctx, authentication{attempt: auth.id}, poll)
	}
	return nil
}

func (s *Server) handleLogin(ctx context.Context, id string, command protocol.Command) (bool, error) {
	write := func() error {
		if s.isReadOnly() {
			return errReadOnlyWrite
		}
		return nil
	}
	switch c := command.(type) {
	case protocol.LoginCancelCommand:
		requested := s.loginActive()
		s.cancelLogin()
		return true, s.sendResult(id, map[string]any{"requested": requested})
	case protocol.LoginCommand:
		if err := write(); err != nil {
			return true, err
		}
		return true, s.beginLogin(ctx, id, c.Provider)
	case protocol.LoginCompleteCommand:
		if err := write(); err != nil {
			return true, err
		}
		work, err := s.completeLogin(c.Input.Expose())
		if err != nil {
			return true, err
		}
		s.startAuth(ctx, authentication{id: id}, work)
		return true, nil
	case protocol.LoginEndpointCommand:
		if err := write(); err != nil {
			return true, err
		}
		s.cancelLogin()
		name, err := endpointName(c.Name)
		if err != nil {
			return true, err
		}
		key := c.Key.Expose()
		if len(key) > 16384 || strings.ContainsRune(key, 0) {
			return true, errors.New("invalid login input")
		}
		kind := models.Kind(protocol.EndpointPrefix + name)
		url, err := checkedEndpoint(kind, c.URL)
		if err != nil {
			return true, err
		}
		s.startAuth(ctx, authentication{id: id}, s.saveEndpoint(kind, url, key))
		return true, nil
	}
	return false, nil
}

func (s *Server) beginLogin(ctx context.Context, id, name string) error {
	kind, ok := models.ParseKind(name)
	if !ok {
		return errors.New(invalidProviderName)
	}
	s.cancelLogin()
	if kind.SupportsDeviceLogin() {
		open := s.deviceFlow
		if open == nil {
			open = models.NewDeviceFlow
		}
		flow, err := open(kind)
		if err != nil {
			return err
		}
		s.startAuth(ctx, authentication{id: id, start: true}, s.startDevice(kind, flow))
		return nil
	}
	pending := &pendingLogin{kind: kind, named: name != "openai-compatible", started: time.Now()}
	challenge := map[string]any{"provider": string(kind), "method": "api_key", "url": nil,
		"automatic": false, "notice": nil, "endpoint": nil}
	switch {
	case compatibleProvider(kind) && !pending.named:
		challenge["method"] = "compatible_name"
	case compatibleProvider(kind):
		challenge["method"] = "compatible_endpoint"
		config := s.app.Config()
		if endpoint := config.EndpointFor(kind); endpoint != nil {
			challenge["endpoint"] = *endpoint
		}
	case kind.Subscription():
		flow, err := models.BeginOAuth(kind)
		if err != nil {
			return err
		}
		pending.flow = flow
		challenge["method"], challenge["url"] = "oauth", flow.AuthorizationURL()
		if pending.callback, err = flow.Listen(); err != nil {
			challenge["notice"] = "Local callback unavailable. Manual paste is still available."
		}
		challenge["automatic"] = pending.callback != nil
	case kind.IsCommandCode():
		challenge["url"] = "https://commandcode.ai/studio"
	}
	s.login.pending, s.login.id = pending, id
	return s.sendResult(id, challenge)
}

func (s *Server) startDevice(kind models.Kind, flow models.DeviceFlow) func(context.Context) (loginApply, error) {
	return func(ctx context.Context) (loginApply, error) {
		authorization, err := flow.Start(ctx)
		if err != nil {
			return nil, err
		}
		return func() (map[string]any, error) {
			s.login.poll = func(ctx context.Context) (loginApply, error) {
				credential, err := flow.Wait(ctx, authorization)
				if err != nil {
					return nil, err
				}
				return func() (map[string]any, error) { return s.saveDeviceLogin(kind, credential) }, nil
			}
			return map[string]any{
				"provider": string(kind), "method": "device", "url": authorization.VerificationURL,
				"verification_url": authorization.VerificationURL, "user_code": authorization.UserCode,
				"interval": int64(authorization.Interval / time.Second), "expires_in": int64(authorization.ExpiresIn / time.Second),
				"automatic": false,
				"notice":    "Open the URL in a browser, enter the code, and approve access. This login finishes automatically.",
			}, nil
		}, nil
	}
}

// saveDeviceLogin keeps any API key account and selects the new login.
func (s *Server) saveDeviceLogin(kind models.Kind, credential models.Credential) (map[string]any, error) {
	store := harness.CredentialStore(s.stateDir())
	account, err := store.UpsertAccount(kind.CredentialID(), credential)
	if err != nil {
		return nil, err
	}
	if err := store.Select(kind.CredentialID(), account.ID); err != nil {
		return nil, err
	}
	_ = harness.InvalidateDiscovery(s.stateDir(), kind)
	return map[string]any{"provider": string(kind), "method": "device", "status": "success", "account": account.ID,
		"message": "Signed in to the OpenCode Go subscription. Existing API keys were preserved. Use /model to select opencode-go."}, nil
}

func endpointName(input string) (string, error) {
	name := strings.TrimPrefix(strings.TrimSpace(input), protocol.EndpointPrefix)
	if !protocol.ValidEndpointName(name) {
		return "", errors.New("enter a name of 1 to 32 lowercase letters, digits, - or _")
	}
	return name, nil
}

func checkedEndpoint(kind models.Kind, input string) (string, error) {
	endpoint := strings.TrimSpace(input)
	if endpoint == "" || len(endpoint) > 4096 {
		return "", errors.New("enter a valid endpoint URL")
	}
	if _, err := models.NewHTTPProvider(kind, "validation", models.NewSecret(""), endpoint, ""); err != nil {
		return "", err
	}
	return endpoint, nil
}

// completeLogin takes the pending login and returns the step that the input
// completes.
func (s *Server) completeLogin(input string) (func(context.Context) (loginApply, error), error) {
	pending := s.login.pending
	if pending == nil {
		return nil, errors.New(noLogin)
	}
	s.login.pending = nil
	pending.close()
	if time.Since(pending.started) > loginLifetime {
		return nil, errors.New("login expired; run /login again")
	}
	if len(input) > 16384 || strings.ContainsRune(input, 0) {
		return nil, errors.New("invalid login input")
	}
	if compatibleProvider(pending.kind) {
		return s.completeCompatible(pending, input)
	}
	state := s.stateDir()
	return func(ctx context.Context) (loginApply, error) {
		ctx, cancel := context.WithTimeout(ctx, time.Minute)
		defer cancel()
		var credential models.Credential
		if pending.flow != nil {
			exchanged, err := pending.flow.Exchange(ctx, input)
			if err != nil {
				return nil, err
			}
			credential = exchanged
		} else {
			trimmed := strings.TrimSpace(input)
			key, err := models.ResolveKey(&trimmed, nil, nil)
			if err != nil {
				return nil, err
			}
			credential = models.NewAPIKey(key.Expose())
		}
		email, found := models.NewQuotaClient().ProfileEmail(ctx, pending.kind, credential)
		return func() (map[string]any, error) {
			store := harness.CredentialStore(state)
			provider := pending.kind.CredentialID()
			account, err := store.UpsertAccount(provider, credential)
			if err != nil {
				return nil, err
			}
			if found {
				_ = store.LabelIfEmpty(provider, account.ID, email)
			}
			_ = harness.InvalidateDiscovery(state, pending.kind)
			var message string
			switch {
			case pending.kind == models.CommandCode:
				message = "Command Code API key saved. Launch environment keys take precedence. Use /model to select commandcode."
			case pending.kind == models.CommandCodeSub:
				message = "Command Code subscription key saved. Use /model to select commandcode-sub."
			case pending.kind.Subscription():
				message = "Signed in. Use /model to select this subscription route."
			case pending.kind == models.OpenCodeGo:
				message = "Go API key saved. Launch environment keys take precedence. Use /model to select opencode-go. This route never falls back to Zen."
			default:
				message = "API key saved. Launch environment keys take precedence. Use /model to select the API route (API billing)."
			}
			return map[string]any{"provider": string(pending.kind), "message": message, "account": account.ID}, nil
		}, nil
	}, nil
}

func (s *Server) completeCompatible(pending *pendingLogin, input string) (func(context.Context) (loginApply, error), error) {
	// next keeps the login open for the following answer.
	next := func(method string) func(context.Context) (loginApply, error) {
		return func(context.Context) (loginApply, error) {
			return func() (map[string]any, error) {
				s.login.pending = pending
				return map[string]any{"provider": "openai-compatible", "method": method, "automatic": false}, nil
			}, nil
		}
	}
	if !pending.named {
		name, err := endpointName(input)
		if err != nil {
			s.login.pending = pending
			return nil, err
		}
		pending.kind, pending.named = models.Kind(protocol.EndpointPrefix+name), true
		return next("compatible_endpoint"), nil
	}
	if pending.endpoint == "" {
		endpoint, err := checkedEndpoint(pending.kind, input)
		if err != nil {
			s.login.pending = pending
			return nil, err
		}
		pending.endpoint = endpoint
		return next("compatible_key"), nil
	}
	return s.saveEndpoint(pending.kind, pending.endpoint, input), nil
}

// saveEndpoint discovers the models, then stores the key, URL and first model.
func (s *Server) saveEndpoint(kind models.Kind, endpoint, input string) func(context.Context) (loginApply, error) {
	state := s.stateDir()
	return func(ctx context.Context) (loginApply, error) {
		key := models.NewSecret("")
		if trimmed := strings.TrimSpace(input); trimmed != "" {
			resolved, err := models.ResolveKey(&trimmed, nil, nil)
			if err != nil {
				return nil, err
			}
			key = resolved
		}
		found, err := models.FetchModels(ctx, kind, key, endpoint)
		if err != nil {
			return nil, err
		}
		if len(found) == 0 {
			return nil, errors.New("the endpoint lists no models")
		}
		return func() (map[string]any, error) {
			store := harness.CredentialStore(state)
			account, err := store.UpsertAccount(kind.CredentialID(), models.NewAPIKey(key.Expose()))
			if err != nil {
				return nil, err
			}
			if err := store.Select(kind.CredentialID(), account.ID); err != nil {
				return nil, err
			}
			settings := harness.NewSettingsStore(filepath.Join(state, "settings.json"))
			if err := settings.ConfigureCompatible(kind, endpoint, found[0].ID); err != nil {
				return nil, err
			}
			if err := s.app.UseEndpoint(kind, endpoint, found[0].ID); err != nil {
				return nil, err
			}
			return map[string]any{"provider": string(kind),
				"message": "Endpoint " + string(kind) + " configured. Use /model to choose a discovered model."}, nil
		}, nil
	}
}
