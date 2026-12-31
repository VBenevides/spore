package server

import (
	"errors"
	"strings"

	"github.com/VBenevides/spore/internal/harness"
	"github.com/VBenevides/spore/internal/protocol"
)

func (s *Server) stateDir() string {
	if value, ok := s.snapshot["state_dir"].(string); ok {
		return value
	}
	return ""
}

func (s *Server) sessionID() string {
	if value, ok := s.snapshot["session"].(string); ok {
		return value
	}
	return ""
}

func (s *Server) isReadOnly() bool {
	value, _ := s.snapshot["read_only_host"].(bool)
	return value
}

func (s *Server) goals() (harness.Goals, error) {
	session := s.sessionID()
	if session == "" {
		return harness.Goals{}, errors.New("no active session")
	}
	return harness.SessionGoals(s.stateDir(), session)
}

func (s *Server) handleGoal(command protocol.Command) (any, error) {
	templates := harness.NewGoalTemplates(s.stateDir())
	write := func() error {
		if s.isReadOnly() {
			return errors.New("read-only host inspection does not allow goal writes")
		}
		return nil
	}
	switch c := command.(type) {
	case protocol.GoalListCommand:
		list, err := templates.List()
		if err != nil {
			return nil, err
		}
		if list == nil {
			list = []harness.GoalTemplate{}
		}
		return map[string]any{"goals": list}, nil
	case protocol.GoalStatusCommand:
		goals, err := s.goals()
		if err != nil {
			return nil, err
		}
		return goals.Load()
	case protocol.GoalSetCommand:
		if err := write(); err != nil {
			return nil, err
		}
		goals, err := s.goals()
		if err != nil {
			return nil, err
		}
		return goals.Replace(c.Objective, harness.DefaultGoalBudget(), nil)
	case protocol.GoalClearCommand:
		if err := write(); err != nil {
			return nil, err
		}
		goals, err := s.goals()
		if err != nil {
			return nil, err
		}
		if err := goals.Clear(); err != nil {
			return nil, err
		}
		return map[string]any{"cleared": true}, nil
	case protocol.GoalPauseCommand:
		if err := write(); err != nil {
			return nil, err
		}
		goals, err := s.goals()
		if err != nil {
			return nil, err
		}
		loaded, err := goals.Load()
		if err != nil {
			return nil, err
		}
		if loaded == nil {
			return nil, errors.New("no goal is recorded")
		}
		if loaded.Status != harness.GoalActive {
			return loaded, nil
		}
		return goals.Pause()
	case protocol.GoalResumeCommand:
		if err := write(); err != nil {
			return nil, err
		}
		goals, err := s.goals()
		if err != nil {
			return nil, err
		}
		loaded, err := goals.Load()
		if err != nil {
			return nil, err
		}
		if loaded != nil && loaded.Status == harness.GoalActive {
			return loaded, nil
		}
		return goals.Resume()
	case protocol.GoalSaveCommand:
		if err := write(); err != nil {
			return nil, err
		}
		goals, err := s.goals()
		if err != nil {
			return nil, err
		}
		current, err := goals.Load()
		if err != nil {
			return nil, err
		}
		if current == nil {
			return nil, errors.New("no goal is recorded")
		}
		title := strings.NewReplacer("-", " ", "_", " ").Replace(c.Name)
		return templates.Save(c.Name, title, current.Objective, current.Budget)
	case protocol.GoalSelectCommand:
		if err := write(); err != nil {
			return nil, err
		}
		template, err := templates.Get(c.Name)
		if err != nil {
			return nil, err
		}
		if template == nil {
			return nil, errors.New("no goal template with this name exists")
		}
		goals, err := s.goals()
		if err != nil {
			return nil, err
		}
		return goals.Replace(template.Objective, template.Budget, nil)
	case protocol.GoalUpdateCommand:
		if err := write(); err != nil {
			return nil, err
		}
		return templates.Update(c.Name, c.Objective)
	case protocol.GoalDeleteCommand:
		if err := write(); err != nil {
			return nil, err
		}
		if err := templates.Delete(c.Name); err != nil {
			return nil, err
		}
		return map[string]any{"deleted": c.Name}, nil
	}
	return nil, errors.New("unknown goal command")
}
