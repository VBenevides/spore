package server

import (
	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

// handleModels serves model and account commands.
func (s *Server) handleModels(id string, command protocol.Command) (bool, error) {
	// listModels waits for providers, so it runs outside the request loop.
	listModels := func(extra map[string]any) error {
		config, current := s.app.Config(), s.app.CurrentModelID()
		s.offload(id, func() (any, error) {
			rows, err := harness.ListModelRows(&config, current)
			if err != nil {
				return nil, err
			}
			reply := map[string]any{"models": rows}
			for key, value := range extra {
				reply[key] = value
			}
			return reply, nil
		})
		return nil
	}
	accounts := func(provider *string) ([]protocol.AccountSummary, error) {
		listed, err := harness.ListAccountSummaries(s.stateDir(), provider)
		if err != nil {
			return nil, err
		}
		return listed, s.emitCore(nil, protocol.AccountsStateEvent{Accounts: listed})
	}
	// routeChanged tells the client, or its footer keeps the old route.
	routeChanged := func() error {
		s.updateSnapshot()
		return s.emitState()
	}
	// accountChanged answers a select, logout or move.
	accountChanged := func(provider, key string, detail map[string]any, change func() error) error {
		if err := change(); err != nil {
			return err
		}
		listed, err := harness.ListAccountSummaries(s.stateDir(), &provider)
		if err != nil {
			return err
		}
		if _, err := accounts(nil); err != nil {
			return err
		}
		if err := routeChanged(); err != nil {
			return err
		}
		return s.sendResult(id, map[string]any{"accounts": listed, key: detail})
	}
	writes := func() error {
		if s.isReadOnly() {
			return errReadOnlyWrite
		}
		return nil
	}
	switch c := command.(type) {
	case protocol.ListModelsCommand:
		return true, listModels(nil)
	case protocol.ListAccountsCommand:
		listed, err := accounts(c.Provider)
		if err != nil {
			return true, err
		}
		return true, s.sendResult(id, map[string]any{"accounts": listed})
	case protocol.SelectAccountCommand:
		if err := writes(); err != nil {
			return true, err
		}
		return true, accountChanged(c.Provider, "selected",
			map[string]any{"provider": c.Provider, "account_id": c.AccountID},
			func() error { return harness.SelectAccount(s.stateDir(), c.Provider, c.AccountID) })
	case protocol.LogoutAccountCommand:
		if err := writes(); err != nil {
			return true, err
		}
		return true, accountChanged(c.Provider, "removed",
			map[string]any{"provider": c.Provider, "account_id": c.AccountID},
			func() error { return s.app.LogoutAccount(c.Provider, c.AccountID) })
	case protocol.MoveAccountCommand:
		if err := writes(); err != nil {
			return true, err
		}
		return true, accountChanged(c.Provider, "moved",
			map[string]any{"provider": c.Provider, "account_id": c.AccountID, "delta": c.Delta},
			func() error { return harness.MoveAccount(s.stateDir(), c.Provider, c.AccountID, int(c.Delta)) })
	case protocol.SelectModelCommand:
		if err := writes(); err != nil {
			return true, err
		}
		if err := s.app.SelectModel(c.Provider, c.Model); err != nil {
			return true, err
		}
		if err := routeChanged(); err != nil {
			return true, err
		}
		return true, s.sendResult(id, s.snapshot)
	case protocol.SetThinkingCommand:
		if err := writes(); err != nil {
			return true, err
		}
		if err := s.app.SetThinking(c.Effort); err != nil {
			return true, err
		}
		if err := routeChanged(); err != nil {
			return true, err
		}
		return true, s.sendResult(id, s.snapshot)
	case protocol.AddModelCommand:
		if err := writes(); err != nil {
			return true, err
		}
		if err := s.app.AddModel(c.Provider, c.Model); err != nil {
			return true, err
		}
		return true, listModels(map[string]any{"added": map[string]any{"provider": c.Provider, "id": c.Model}})
	case protocol.RemoveModelCommand:
		if err := writes(); err != nil {
			return true, err
		}
		if err := s.app.RemoveModel(c.Provider, c.Model); err != nil {
			return true, err
		}
		return true, listModels(map[string]any{"removed": map[string]any{"provider": c.Provider, "id": c.Model}})
	}
	return false, nil
}
