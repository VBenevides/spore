package harness

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"syscall"
	"time"
	"unicode"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/models"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/protocol"
)

// SavedSettings are the values in settings.json.
type SavedSettings struct {
	Revision uint64                    `json:"revision"`
	Values   map[string]jsontext.Value `json:"values"`
}

// SettingsStore holds the private user defaults file.
type SettingsStore struct {
	path string
}

// NewSettingsStore returns a store at path.
func NewSettingsStore(path string) *SettingsStore { return &SettingsStore{path: path} }

// Path is the settings file location.
func (s *SettingsStore) Path() string { return s.path }

func settingsInvalid(message string) error { return errors.New(message) }

type settingsLock struct {
	file *os.File
}

func (l *settingsLock) unlock() {
	if l == nil || l.file == nil {
		return
	}
	_ = syscall.Flock(int(l.file.Fd()), syscall.LOCK_UN)
	_ = l.file.Close()
	l.file = nil
}

func (s *SettingsStore) parent() (string, error) {
	parent := filepath.Dir(s.path)
	if parent == "" {
		return "", settingsInvalid("settings need a parent directory")
	}
	if filepath.Clean(s.path) == filepath.Base(s.path) {
		return ".", nil
	}
	return parent, nil
}

func (s *SettingsStore) configPath() (string, error) {
	parent, err := s.parent()
	if err != nil {
		return "", err
	}
	return ConfigPath(parent), nil
}

func (s *SettingsStore) persistedConfig() (*Config, error) {
	path, err := s.configPath()
	if err != nil {
		return nil, err
	}
	if _, err := os.Lstat(path); err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return nil, nil
		}
		return nil, rustIOError(err)
	}
	config, err := LoadConfig(path)
	if err != nil {
		return nil, settingsInvalid("saved configuration is invalid")
	}
	return &config, nil
}

func (s *SettingsStore) lock() (*settingsLock, error) {
	parent, err := s.parent()
	if err != nil {
		return nil, err
	}
	if _, err := os.Stat(parent); err != nil {
		if os.MkdirAll(parent, 0o700) != nil {
			return nil, rustIOError(err)
		}
	}
	ext := filepath.Ext(s.path)
	lockPath := strings.TrimSuffix(s.path, ext) + ".lock"
	fd, err := syscall.Open(lockPath, syscall.O_CREAT|syscall.O_RDWR|syscall.O_NOFOLLOW|syscall.O_CLOEXEC, 0o600)
	if err != nil {
		return nil, rustIOError(err)
	}
	file := os.NewFile(uintptr(fd), lockPath)
	// Another reader or writer holds the lock only for a moment.
	for attempt := 0; syscall.Flock(fd, syscall.LOCK_EX|syscall.LOCK_NB) != nil; attempt++ {
		if attempt == 100 {
			cleanup.Close(file)
			return nil, settingsInvalid("settings are busy; try again")
		}
		time.Sleep(5 * time.Millisecond)
	}
	return &settingsLock{file: file}, nil
}

func (s *SettingsStore) read() (SavedSettings, error) {
	fd, err := syscall.Open(s.path, syscall.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_CLOEXEC, 0)
	if err != nil {
		if errors.Is(err, syscall.ENOENT) {
			return SavedSettings{Values: map[string]jsontext.Value{}}, nil
		}
		return SavedSettings{}, rustIOError(err)
	}
	file := os.NewFile(uintptr(fd), s.path)
	defer cleanup.Close(file)
	info, err := file.Stat()
	if err != nil {
		return SavedSettings{}, rustIOError(err)
	}
	if !info.Mode().IsRegular() || info.Mode().Perm()&0o077 != 0 || info.Size() > 16384 {
		return SavedSettings{}, settingsInvalid("settings must be a private bounded regular file")
	}
	data := make([]byte, 0, min(info.Size(), 16384))
	buffer := make([]byte, 4096)
	for {
		n, readErr := file.Read(buffer)
		if n > 0 {
			data = append(data, buffer[:n]...)
			if len(data) > 16384 {
				return SavedSettings{}, settingsInvalid("settings file exceeds size limit")
			}
		}
		if readErr != nil {
			if errors.Is(readErr, io.EOF) {
				break
			}
			return SavedSettings{}, rustIOError(readErr)
		}
	}
	var saved SavedSettings
	if err := json.Unmarshal(data, &saved, json.RejectUnknownMembers(true)); err != nil {
		return SavedSettings{}, settingsInvalid("invalid settings file; contents were not logged")
	}
	if saved.Values == nil {
		saved.Values = map[string]jsontext.Value{}
	}
	if legacy, ok := saved.Values["max_agents"]; ok {
		delete(saved.Values, "max_agents")
		if _, exists := saved.Values["max_subagents"]; !exists {
			saved.Values["max_subagents"] = legacy
		}
	}
	if len(saved.Values) > 0 {
		update := protocol.SettingsUpdate{Revision: saved.Revision, Changes: saved.Values}
		if err := update.Validate(); err != nil {
			return SavedSettings{}, settingsInvalid(err.Error())
		}
	}
	return saved, nil
}

// Load reads the saved settings under the store lock.
func (s *SettingsStore) Load() (SavedSettings, error) {
	lock, err := s.lock()
	if err != nil {
		return SavedSettings{}, err
	}
	defer lock.unlock()
	return s.read()
}

func settingsNestedSet(fields map[string]jsontext.Value, defaults map[string]jsontext.Value, group, field string, value jsontext.Value) error {
	nested := map[string]jsontext.Value{}
	if raw, ok := fields[group]; ok && raw.Kind() == '{' {
		if err := json.Unmarshal(raw, &nested); err != nil {
			return err
		}
	} else if raw, ok := fields[group]; ok && raw.Kind() != 'n' {
		return settingsInvalid("saved configuration is invalid")
	}
	if value.Kind() == 'n' {
		defaultGroup := map[string]jsontext.Value{}
		if raw, ok := defaults[group]; ok {
			_ = json.Unmarshal(raw, &defaultGroup)
		}
		nested[field] = defaultGroup[field].Clone()
	} else {
		nested[field] = value.Clone()
	}
	fields[group] = jsonTextValue(nested)
	return nil
}

func applySettingsSkill(fields map[string]jsontext.Value, config *Config, key string, value jsontext.Value) error {
	index := strings.LastIndex(key, ".")
	if index < 0 {
		return settingsInvalid("invalid skill setting")
	}
	name, field := key[:index], key[index+1:]
	skills := map[string]jsontext.Value{}
	if raw, ok := fields["skills"]; ok {
		if raw.Kind() != '{' || json.Unmarshal(raw, &skills) != nil {
			return settingsInvalid("invalid skill preferences")
		}
	} else {
		return settingsInvalid("invalid skill preferences")
	}
	preference := skills[name]
	var raw map[string]jsontext.Value
	if preference.Kind() == '{' {
		if err := json.Unmarshal(preference, &raw); err != nil {
			return settingsInvalid("invalid skill preferences")
		}
	} else {
		raw = jsonTextMembers(skillPreference(config, name))
	}
	raw[field] = value.Clone()
	skills[name] = jsonTextValue(raw)
	fields["skills"] = jsonTextValue(skills)
	return nil
}

func applySettingsRole(fields map[string]jsontext.Value, key, role string, value jsontext.Value) error {
	sources := protocol.RoleSources(key)
	choice := ""
	if value.Kind() == '"' {
		_ = json.Unmarshal(value, &choice)
	}
	source := slices.Contains(sources, choice)
	if !source && choice != "" {
		if _, err := ParseRoleRoute(choice); err != nil {
			return settingsInvalid(err.Error())
		}
	}
	for _, item := range []struct {
		name string
		keep bool
	}{
		{"roles", !source && choice != ""},
		{"role_sources", source && choice != sources[0]},
	} {
		entries := map[string]jsontext.Value{}
		if raw, ok := fields[item.name]; ok && raw.Kind() == '{' {
			if json.Unmarshal(raw, &entries) != nil {
				return settingsInvalid("invalid model roles")
			}
		} else if raw, ok := fields[item.name]; ok && raw.Kind() != 'n' {
			return settingsInvalid("invalid model roles")
		}
		if item.keep {
			entries[role] = value.Clone()
		} else {
			delete(entries, role)
		}
		fields[item.name] = jsonTextValue(entries)
	}
	return nil
}

func applySettingsGit(fields, defaults map[string]jsontext.Value, field string, value jsontext.Value) error {
	if field != "name" && field != "email" {
		return settingsInvalid("invalid Git identity setting")
	}
	trimmed := value.Clone()
	if value.Kind() == '"' {
		var text string
		if json.Unmarshal(value, &text) == nil {
			trimmed = jsonTextString(strings.TrimSpace(text))
		}
	}
	git := map[string]jsontext.Value{}
	if raw, ok := fields["git"]; ok {
		if raw.Kind() == '{' {
			if json.Unmarshal(raw, &git) != nil {
				return settingsInvalid("saved configuration is invalid")
			}
		} else if raw.Kind() != 'n' {
			return settingsInvalid("saved configuration is invalid")
		}
	} else if raw, ok := defaults["git"]; ok && raw.Kind() == '{' {
		_ = json.Unmarshal(raw, &git)
	}
	git[field] = trimmed
	fields["git"] = jsonTextValue(git)
	return nil
}

func applySettingsDefaultModel(fields map[string]jsontext.Value, defaultModels map[string]jsontext.Value, slot string, value jsontext.Value) error {
	routes := map[string]jsontext.Value{}
	raw, exists := fields["default_models"]
	if !exists || raw.Kind() == 'n' {
		for key, route := range defaultModels {
			routes[key] = route.Clone()
		}
	} else if raw.Kind() != '{' || json.Unmarshal(raw, &routes) != nil {
		return settingsInvalid("invalid default models")
	}
	routes[slot] = value.Clone()
	fields["default_models"] = jsonTextValue(routes)
	return nil
}

func applySettingsGeneral(fields, defaults map[string]jsontext.Value, key string, value jsontext.Value) {
	switch key {
	case "agent_backend":
		preset := value.Clone()
		if value.Kind() == 'n' {
			preset = jsonTextString("spore-regular")
		}
		fields[key] = jsonTextValue(map[string]jsontext.Value{"preset": preset})
	case "auto_resume":
		fields["interactive_resume"] = value.Clone()
		if value.Kind() == 'f' {
			fields[key] = value.Clone()
		}
	case "container_image":
		var text string
		if value.Kind() == '"' && json.Unmarshal(value, &text) == nil && text == "" {
			fields[key] = jsonTextNull()
		} else {
			fields[key] = value.Clone()
		}
	case "provider":
		var text string
		if value.Kind() == '"' && json.Unmarshal(value, &text) == nil && text == "openai" {
			fields[key] = jsonTextString("open_ai")
		} else {
			fields[key] = value.Clone()
		}
	default:
		if value.Kind() == 'n' {
			if def, ok := defaults[key]; ok {
				fields[key] = def.Clone()
			} else {
				fields[key] = jsonTextNull()
			}
		} else {
			fields[key] = value.Clone()
		}
	}
}

func applySettingsChange(fields map[string]jsontext.Value, config *Config, defaults, defaultModels map[string]jsontext.Value, key string, value jsontext.Value) error {
	switch {
	case strings.HasPrefix(key, "skills."):
		return applySettingsSkill(fields, config, strings.TrimPrefix(key, "skills."), value)
	case strings.HasPrefix(key, "extensions."):
		name := strings.TrimPrefix(key, "extensions.")
		if !slices.Contains(protocol.ExtensionNames, name) {
			return settingsInvalid("unknown extension")
		}
		return settingsNestedSet(fields, defaults, "extensions", name, value)
	case strings.HasPrefix(key, "api_proxy."):
		return settingsNestedSet(fields, defaults, "api_proxy", strings.TrimPrefix(key, "api_proxy."), value)
	case strings.HasPrefix(key, "roles."):
		return applySettingsRole(fields, key, strings.TrimPrefix(key, "roles."), value)
	case strings.HasPrefix(key, "guard."):
		return settingsNestedSet(fields, defaults, "permissions", strings.TrimPrefix(key, "guard."), value)
	case strings.HasPrefix(key, "context_prune."):
		return settingsNestedSet(fields, defaults, "context_prune", strings.TrimPrefix(key, "context_prune."), value)
	case strings.HasPrefix(key, "git."):
		return applySettingsGit(fields, defaults, strings.TrimPrefix(key, "git."), value)
	case strings.HasPrefix(key, "default_models."):
		return applySettingsDefaultModel(fields, defaultModels, strings.TrimPrefix(key, "default_models."), value)
	}
	applySettingsGeneral(fields, defaults, key, value)
	return nil
}

func updatedSettingsConfig(config *Config, update protocol.SettingsUpdate) (Config, error) {
	defaultModels := jsonTextMembers(config.EffectiveDefaultModels())
	defaultsConfig := DefaultConfig()
	defaults := jsonTextMembers(defaultsConfig)
	values := jsonTextMembers(config)
	for _, key := range slices.Sorted(maps.Keys(update.Changes)) {
		value := update.Changes[key]
		if key == "approval_policy" {
			values["permission_mode"] = jsonTextNull()
		} else if !strings.HasPrefix(key, "interface.") {
			if err := applySettingsChange(values, config, defaults, defaultModels, key, value); err != nil {
				return Config{}, err
			}
		}
	}
	data, err := protocol.Encode(values)
	if err != nil {
		return Config{}, settingsInvalid("configuration serialization failed")
	}
	var configOut = DefaultConfig()
	if err := protocol.Decode(data, &configOut); err != nil {
		return Config{}, settingsInvalid("saved configuration is invalid")
	}
	configOut.migrateDiscoveryTools()
	configOut.dropRemovedTools()
	configOut.ResolveReasoning()
	if err := configOut.Validate(); err != nil {
		return Config{}, settingsInvalid(err.Error())
	}
	return configOut, nil
}

// ValidateConfigUpdate checks an update against the current launch.
func ValidateConfigUpdate(config *Config, update protocol.SettingsUpdate) error {
	if err := update.Validate(); err != nil {
		return settingsInvalid(err.Error())
	}
	_, err := updatedSettingsConfig(config, update)
	return err
}

func settingsAuthRow(route, value string) protocol.Setting {
	restriction := "Use Login; credentials are not settings values"
	return protocol.Setting{
		Key: "auth." + route, Group: "Auth & Models", Value: jsonTextString(value),
		Saved: jsonTextNull(), Source: "credential service", Scope: "user credential",
		Application: "Login action", Restriction: &restriction, Choices: settingsEmptyChoices(),
		Confirmation: nil, Kind: "status",
		Description: "Credential presence only. Secrets never enter settings.",
		Default:     jsonTextNull(), MaxLength: 0, Order: 900,
	}
}

func writeSavedSettings(path, parent string, saved SavedSettings) error {
	data, err := protocol.Encode(saved)
	if err != nil {
		return settingsInvalid("settings serialization failed")
	}
	temporary, err := os.CreateTemp(parent, ".tmp*")
	if err != nil {
		return rustIOError(err)
	}
	name := temporary.Name()
	defer cleanup.Remove(name)
	if _, err := temporary.Write(data); err != nil {
		cleanup.Close(temporary)
		return rustIOError(err)
	}
	if err := temporary.Sync(); err != nil {
		cleanup.Close(temporary)
		return rustIOError(err)
	}
	if err := temporary.Close(); err != nil {
		return rustIOError(err)
	}
	if err := os.Rename(name, path); err != nil {
		return rustIOError(err)
	}
	dir, err := os.Open(parent)
	if err != nil {
		return rustIOError(err)
	}
	defer cleanup.Close(dir)
	if err := dir.Sync(); err != nil {
		return rustIOError(err)
	}
	return nil
}

// SaveGeneral writes the non-interface changes to config.yml.
func (s *SettingsStore) saveGeneral(update protocol.SettingsUpdate, persisted *Config) error {
	var config Config
	if persisted != nil {
		config = *persisted
	} else {
		config = DefaultConfig()
		parent, err := s.parent()
		if err != nil {
			return err
		}
		if config.StateDir != parent {
			config.StateDir = parent
		}
	}
	updated, err := updatedSettingsConfig(&config, update)
	if err != nil {
		return err
	}
	path, err := s.configPath()
	if err != nil {
		return err
	}
	return updated.SaveYAML(path)
}

// GuardLists returns the settings revision and the persisted guard lists.
func (s *SettingsStore) GuardLists() (uint64, PermissionsConfig, error) {
	var permissions *PermissionsConfig
	persisted, err := s.persistedConfig()
	if err != nil {
		return 0, PermissionsConfig{}, err
	}
	if persisted != nil {
		copied := persisted.Permissions
		permissions = &copied
	}
	saved, err := s.Load()
	if err != nil {
		return 0, PermissionsConfig{}, err
	}
	if permissions == nil {
		return saved.Revision, DefaultPermissionsConfig(), nil
	}
	return saved.Revision, *permissions, nil
}

// EditGuardList changes one guard list after the stale revision check.
func (s *SettingsStore) EditGuardList(revision *uint64, list, action string, index *int, value *string) error {
	lock, err := s.lock()
	if err != nil {
		return err
	}
	defer lock.unlock()
	saved, err := s.read()
	if err != nil {
		return err
	}
	if revision == nil || *revision != saved.Revision {
		return settingsInvalid("settings changed; reload before applying")
	}
	persisted, err := s.persistedConfig()
	if err != nil {
		return err
	}
	var config Config
	if persisted != nil {
		config = *persisted
	} else {
		config = DefaultConfig()
		parent, _ := s.parent()
		config.StateDir = parent
	}
	defaults := DefaultPermissionsConfig()
	var rows *[]string
	var defaultRows []string
	switch list {
	case "bash_allow":
		rows, defaultRows = &config.Permissions.BashAllow, defaults.BashAllow
	case "bash_deny":
		rows, defaultRows = &config.Permissions.BashDeny, defaults.BashDeny
	case "protected_paths":
		rows, defaultRows = &config.Permissions.ProtectedPaths, defaults.ProtectedPaths
	default:
		return settingsInvalid("unknown guard list")
	}
	row := ""
	if value != nil {
		row = strings.TrimSpace(*value)
	}
	if index != nil && (*index < 0 || *index >= len(*rows)) {
		index = nil
	}
	rowAllowed := func(rows []string) (string, error) {
		if row == "" || strings.ContainsFunc(row, unicode.IsControl) {
			return "", settingsInvalid("the row is empty or holds control characters")
		}
		position := slices.Index(rows, row)
		if position >= 0 && (index == nil || *index != position) {
			return "", settingsInvalid("this row already exists")
		}
		return row, nil
	}
	switch action {
	case "add":
		checked, err := rowAllowed(*rows)
		if err != nil {
			return err
		}
		*rows = append(*rows, checked)
	case "update":
		if index == nil {
			return settingsInvalid("that row does not exist")
		}
		checked, err := rowAllowed(*rows)
		if err != nil {
			return err
		}
		(*rows)[*index] = checked
	case "delete":
		if index == nil {
			return settingsInvalid("that row does not exist")
		}
		*rows = slices.Delete(*rows, *index, *index+1)
	case "reset":
		*rows = append([]string{}, defaultRows...)
	default:
		return settingsInvalid("that row does not exist")
	}
	if _, err := policy.NewGuard(config.GuardPolicy()); err != nil {
		return settingsInvalid(err.Error())
	}
	if err := config.Validate(); err != nil {
		return settingsInvalid(err.Error())
	}
	path, err := s.configPath()
	if err != nil {
		return err
	}
	if err := config.SaveYAML(path); err != nil {
		return err
	}
	if saved.Revision == ^uint64(0) {
		return settingsInvalid("settings revision exhausted")
	}
	saved.Revision++
	parent, err := s.parent()
	if err != nil {
		return err
	}
	return writeSavedSettings(s.path, parent, saved)
}

// ForgetPermissionMode removes the deprecated preset from state configuration.
func (s *SettingsStore) ForgetPermissionMode() error {
	lock, err := s.lock()
	if err != nil {
		return err
	}
	defer lock.unlock()
	config, err := s.persistedConfig()
	if err != nil || config == nil {
		return err
	}
	if config.PermissionMode == nil {
		return nil
	}
	config.PermissionMode = nil
	path, err := s.configPath()
	if err != nil {
		return err
	}
	return config.SaveYAML(path)
}

// EndpointInUse reports whether a saved model choice names this endpoint.
func (s *SettingsStore) EndpointInUse(kind models.Kind) (bool, error) {
	config, err := s.persistedConfig()
	if err != nil || config == nil {
		return false, err
	}
	prefix := string(kind) + "/"
	if config.Provider != nil && *config.Provider == kind {
		return true, nil
	}
	for _, route := range config.EffectiveDefaultModels().Routes() {
		if route.Route.Provider == kind {
			return true, nil
		}
	}
	if config.PinnedModel != nil && config.PinnedModel.Provider == kind {
		return true, nil
	}
	for _, route := range config.Roles {
		if route.Provider == kind {
			return true, nil
		}
	}
	return strings.HasPrefix(config.APIProxy.ProviderModel, prefix), nil
}

// RemoveEndpoint removes one named endpoint from saved configuration.
func (s *SettingsStore) RemoveEndpoint(kind models.Kind) error {
	name, ok := kind.Endpoint()
	if !ok {
		return nil
	}
	lock, err := s.lock()
	if err != nil {
		return err
	}
	defer lock.unlock()
	config, err := s.persistedConfig()
	if err != nil || config == nil {
		return err
	}
	delete(config.Endpoints, name)
	if kind == models.Compatible {
		config.Endpoint = nil
	}
	path, err := s.configPath()
	if err != nil {
		return err
	}
	return config.SaveYAML(path)
}

// ConfigureCompatible saves one explicitly logged-in compatible endpoint.
func (s *SettingsStore) ConfigureCompatible(kind models.Kind, endpoint, model string) error {
	name, ok := kind.Endpoint()
	if !ok {
		return settingsInvalid("not an OpenAI-compatible endpoint")
	}
	if _, err := models.NewHTTPProvider(kind, model, models.NewSecret(""), endpoint, ""); err != nil {
		return settingsInvalid(err.Error())
	}
	changes := map[string]jsontext.Value{
		"provider": jsonTextString(string(kind)),
		"model":    jsonTextString(model),
	}
	lock, err := s.lock()
	if err != nil {
		return err
	}
	defer lock.unlock()
	saved, err := s.read()
	if err != nil {
		return err
	}
	update := protocol.SettingsUpdate{Revision: saved.Revision, Changes: changes}
	if err := update.Validate(); err != nil {
		return settingsInvalid(err.Error())
	}
	changes["endpoint"] = jsonTextString(endpoint)
	persisted, err := s.persistedConfig()
	if err != nil {
		return err
	}
	var config Config
	if persisted != nil {
		config = *persisted
	} else {
		config = DefaultConfig()
		parent, _ := s.parent()
		config.StateDir = parent
	}
	if config.Provider != nil {
		if oldName, compatible := config.Provider.Endpoint(); compatible && config.Endpoint != nil {
			config.Endpoints[oldName] = *config.Endpoint
		}
	}
	if config.Endpoints == nil {
		config.Endpoints = map[string]string{}
	}
	config.Endpoints[name] = endpoint
	if err := s.saveGeneral(protocol.SettingsUpdate{Revision: saved.Revision, Changes: changes}, &config); err != nil {
		return err
	}
	for key := range saved.Values {
		if !strings.HasPrefix(key, "interface.") {
			delete(saved.Values, key)
		}
	}
	if saved.Revision == ^uint64(0) {
		return settingsInvalid("settings revision exhausted")
	}
	saved.Revision++
	parent, err := s.parent()
	if err != nil {
		return err
	}
	return writeSavedSettings(s.path, parent, saved)
}

// Apply saves one authorized settings update.
func (s *SettingsStore) Apply(update protocol.SettingsUpdate) (SavedSettings, error) {
	lock, err := s.lock()
	if err != nil {
		return SavedSettings{}, err
	}
	defer lock.unlock()
	saved, err := s.read()
	if err != nil {
		return SavedSettings{}, err
	}
	if err := SettingsAuthorize(update, saved.Revision, true); err != nil {
		return SavedSettings{}, settingsInvalid(err.Error())
	}
	persisted, err := s.persistedConfig()
	if err != nil {
		return SavedSettings{}, err
	}
	hasGeneral := false
	for key := range update.Changes {
		if !strings.HasPrefix(key, "interface.") {
			hasGeneral = true
			break
		}
	}
	if hasGeneral {
		if err := s.saveGeneral(update, persisted); err != nil {
			return SavedSettings{}, err
		}
	}
	if value, ok := update.Changes["approval_policy"]; ok && value.Kind() == '"' {
		var text string
		if json.Unmarshal(value, &text) == nil {
			if mode, ok := policy.ParseApprovalMode(text); ok {
				parent, _ := s.parent()
				if err := WriteApprovalMode(parent, mode); err != nil {
					return SavedSettings{}, rustIOError(err)
				}
			}
		}
	}
	values := map[string]jsontext.Value{}
	for key, value := range saved.Values {
		values[key] = value
	}
	for key, value := range update.Changes {
		if !strings.HasPrefix(key, "interface.") {
			continue
		}
		if value.Kind() == 'n' {
			delete(values, key)
		} else {
			values[key] = value.Clone()
		}
	}
	if persisted != nil || hasGeneral {
		for key := range values {
			if !strings.HasPrefix(key, "interface.") {
				delete(values, key)
			}
		}
	}
	if saved.Revision == ^uint64(0) {
		return SavedSettings{}, settingsInvalid("settings revision exhausted")
	}
	saved.Revision++
	saved.Values = values
	parent, err := s.parent()
	if err != nil {
		return SavedSettings{}, err
	}
	if err := writeSavedSettings(s.path, parent, saved); err != nil {
		return SavedSettings{}, err
	}
	return saved, nil
}

func settingsMarkSaved(entry *protocol.Setting, config *Config, values, general map[string]jsontext.Value) {
	if strings.HasPrefix(entry.Key, "interface.") {
		if value, ok := values[entry.Key]; ok {
			entry.Saved = value.Clone()
			entry.Value = value.Clone()
			entry.Source = "saved user default"
		}
		return
	}
	if config.ReadOnlyHost && strings.HasPrefix(entry.Key, "guard.") {
		return
	}
	if general != nil {
		if value, ok := general[entry.Key]; ok {
			entry.Saved = value.Clone()
		} else if entry.Key == "git.name" || entry.Key == "git.email" {
			entry.Value = jsonTextNull()
		}
		return
	}
	if value, ok := values[entry.Key]; ok {
		entry.Saved = value.Clone()
	}
}

func settingsShowOldPreset(snapshot *protocol.SettingsSnapshot, config *Config, persisted *Config) {
	if persisted == nil || persisted.PermissionMode == nil || config.ReadOnlyHost {
		return
	}
	preset := *persisted.PermissionMode
	for i := range snapshot.Entries {
		entry := &snapshot.Entries[i]
		if entry.Key != "approval_policy" {
			continue
		}
		launch := DefaultConfig()
		launch.PermissionMode = &preset
		mode, ok := launch.LaunchApprovalPolicy()
		if !ok {
			return
		}
		entry.Value = jsonTextString(string(mode))
		entry.Source = "old permission_mode"
		entry.Description = fmt.Sprintf("Old permission_mode `%s` still sets this value at launch. Save a policy to remove it. %s", string(preset), entry.Description)
		return
	}
}

func settingsAccountCount(stored int, fromEnvironment bool) string {
	count := stored
	if fromEnvironment {
		count++
	}
	suffix := "s"
	if count == 1 {
		suffix = ""
	}
	return fmt.Sprintf("%d account%s", count, suffix)
}

func environmentHasValue(variable string) bool {
	value, ok := os.LookupEnv(variable)
	return ok && strings.TrimSpace(value) != ""
}

func pushAccountRows(snapshot *protocol.SettingsSnapshot, config *Config) error {
	credentials := CredentialStore(config.StateDir)
	rows := []struct {
		route       string
		id          string
		environment *string
	}{
		{"codex", "codex", nil},
		{"claude", "claude", nil},
		{"openai", "openai-api", stringPointer("OPENAI_API_KEY")},
		{"anthropic", "anthropic-api", stringPointer("ANTHROPIC_API_KEY")},
		{"opencode", "opencode", stringPointer("OPENCODE_API_KEY")},
		{"opencode-go", "opencode-go", stringPointer("OPENCODE_GO_API_KEY")},
		{"commandcode", "commandcode", stringPointer("COMMAND_CODE_API_KEY")},
		{"commandcode-sub", "commandcode-sub", stringPointer("COMMAND_CODE_SUB_API_KEY")},
	}
	for _, row := range rows {
		snapshotStore, err := credentials.Snapshot()
		if err != nil {
			return errors.New(err.Error())
		}
		stored := len(snapshotStore.Accounts(row.id))
		fromEnvironment := row.environment != nil && environmentHasValue(*row.environment)
		snapshot.Entries = append(snapshot.Entries, settingsAuthRow(row.route, settingsAccountCount(stored, fromEnvironment)+" configured"))
	}
	for _, endpoint := range compatibleEndpoints(config) {
		snapshotStore, err := credentials.Snapshot()
		if err != nil {
			return errors.New(err.Error())
		}
		stored := len(snapshotStore.Accounts(endpoint.Kind.CredentialID()))
		fromEnvironment := environmentHasValue(endpoint.Kind.APIKeyVariable())
		value := endpointOrigin(endpoint.URL) + " · " + settingsAccountCount(stored, fromEnvironment)
		snapshot.Entries = append(snapshot.Entries, settingsAuthRow(string(endpoint.Kind), value))
	}
	snapshot.Entries = append(snapshot.Entries, settingsAuthRow("openai-compatible", "add an endpoint"))
	return nil
}

// Snapshot returns the current settings rows with saved values marked.
func (s *SettingsStore) Snapshot(config *Config) (protocol.SettingsSnapshot, error) {
	saved, err := s.Load()
	if err != nil {
		return protocol.SettingsSnapshot{}, err
	}
	persisted, err := s.persistedConfig()
	if err != nil {
		return protocol.SettingsSnapshot{}, err
	}
	var general map[string]jsontext.Value
	if persisted != nil {
		general = savedGeneralSettingsValues(persisted)
	}
	snapshot := SettingsInventory(config)
	snapshot.Revision = saved.Revision
	for i := range snapshot.Entries {
		settingsMarkSaved(&snapshot.Entries[i], config, saved.Values, general)
	}
	settingsShowOldPreset(&snapshot, config, persisted)
	if err := pushAccountRows(&snapshot, config); err != nil {
		return protocol.SettingsSnapshot{}, err
	}
	templateCount := goalTemplateCount(config.StateDir)
	snapshot.Entries = append(snapshot.Entries, protocol.Setting{
		Key: "goals.manage", Group: "AI Capabilities",
		Value: jsonTextString(fmt.Sprintf("%d templates", templateCount)), Saved: jsonTextNull(),
		Source: "default", Scope: "user default", Application: "Goals menu",
		Restriction: nil, Choices: settingsEmptyChoices(), Confirmation: nil, Kind: "action",
		Description: "Select, save, edit, or delete goal templates.",
		Default:     jsonTextNull(), MaxLength: 0, Order: 950,
	})
	return snapshot, nil
}

func insertExtensionAndGitValues(values, raw map[string]jsontext.Value, config *Config) {
	proxyRaw, _ := func() (map[string]jsontext.Value, bool) {
		m := map[string]jsontext.Value{}
		if rawProxy, ok := raw["api_proxy"]; ok {
			_ = json.Unmarshal(rawProxy, &m)
		}
		return m, true
	}()
	for _, key := range protocol.ProxyKeys {
		field := strings.TrimPrefix(key, "api_proxy.")
		if value, ok := proxyRaw[field]; ok {
			values[key] = value.Clone()
		} else {
			values[key] = jsonTextNull()
		}
	}
	extensionsRaw := map[string]jsontext.Value{}
	if rawExtensions, ok := raw["extensions"]; ok {
		_ = json.Unmarshal(rawExtensions, &extensionsRaw)
	}
	for _, name := range protocol.ExtensionNames {
		if value, ok := extensionsRaw[name]; ok {
			values["extensions."+name] = value.Clone()
		} else {
			values["extensions."+name] = jsonTextNull()
		}
	}
	if config.Git.Name != nil {
		values["git.name"] = jsonTextString(*config.Git.Name)
	}
	if config.Git.Email != nil {
		values["git.email"] = jsonTextString(*config.Git.Email)
	}
}

func insertGroupValues(values, raw map[string]jsontext.Value, config *Config) {
	for _, key := range protocol.RoleKeys {
		values[key] = jsonTextString(RoleValue(config, key))
	}
	permissions := map[string]jsontext.Value{}
	if value, ok := raw["permissions"]; ok {
		_ = json.Unmarshal(value, &permissions)
	}
	for _, key := range protocol.GuardKeys {
		field := strings.TrimPrefix(key, "guard.")
		if value, ok := permissions[field]; ok {
			values[key] = value.Clone()
		} else {
			values[key] = jsonTextNull()
		}
	}
	prune := map[string]jsontext.Value{}
	if value, ok := raw["context_prune"]; ok {
		_ = json.Unmarshal(value, &prune)
	}
	for _, key := range protocol.PruneKeys {
		field := strings.TrimPrefix(key, "context_prune.")
		if value, ok := prune[field]; ok {
			values[key] = value.Clone()
		} else {
			values[key] = jsonTextNull()
		}
	}
	if config.DefaultModels != nil {
		defaults := jsonTextMembers(*config.DefaultModels)
		for _, key := range protocol.DefaultModelKeys {
			slot := strings.TrimPrefix(key, "default_models.")
			if value, ok := defaults[slot]; ok {
				values[key] = value.Clone()
			} else {
				values[key] = jsonTextNull()
			}
		}
	}
}

func savedGeneralSettingsValues(config *Config) map[string]jsontext.Value {
	raw := jsonTextMembers(config)
	values := map[string]jsontext.Value{}
	for _, key := range protocol.ConfigKeys {
		var value jsontext.Value
		switch key {
		case "agent_backend":
			preset := config.AgentBackend.Preset
			if preset == "" {
				preset = "spore-regular"
			}
			value = jsonTextString(string(preset))
		case "provider":
			if config.SelectedProvider() != nil {
				value = jsonTextString(ProviderName(*config.SelectedProvider()))
			} else {
				value = jsonTextNull()
			}
		case "fallback":
			if config.Fallback != nil {
				value = jsonTextString(config.Fallback.Label())
			} else {
				value = jsonTextNull()
			}
		default:
			if rawValue, ok := raw[key]; ok {
				value = rawValue.Clone()
			} else {
				value = jsonTextNull()
			}
		}
		if value.Kind() != 'n' {
			values[key] = value
		}
	}
	insertExtensionAndGitValues(values, raw, config)
	for name, preference := range config.Skills {
		values["skills."+name+".enabled"] = jsonTextBool(preference.Enabled)
		values["skills."+name+".agent_visible"] = jsonTextBool(preference.AgentVisible)
		values["skills."+name+".user_visible"] = jsonTextBool(preference.UserVisible)
	}
	if _, ok := values["auto_resume"]; ok {
		values["auto_resume"] = jsonTextBool(config.InteractiveResume == nil || *config.InteractiveResume)
	}
	insertGroupValues(values, raw, config)
	return values
}

func launchOverrides(key string, args []string) bool {
	flag := "--" + strings.ReplaceAll(key, "_", "-")
	named := false
	for _, arg := range args {
		if arg == flag ||
			(key == "sandbox_ssh_agent" && arg == "--no-sandbox-ssh-agent") ||
			(key == "mode" && slices.Contains([]string{"--exec", "--plan", "--act", "--ask"}, arg)) {
			named = true
			break
		}
	}
	if named {
		return true
	}
	if key == "model" && slices.Contains(args, "--provider") {
		return true
	}
	return false
}

// ApplyDefaults loads legacy settings.json defaults into one launch.
func ApplyDefaults(config *Config, args []string) error {
	explicitRoute := slices.Contains(args, "--provider") || slices.Contains(args, "--model")
	if explicitRoute {
		config.DefaultModelOverride = true
	} else if slices.Contains(args, "--reasoning-effort") && config.DefaultModels != nil {
		for _, slot := range config.DefaultModels.RoutesMut() {
			if slot.Route != nil {
				slot.Route.Thinking = config.ReasoningEffort
				break
			}
		}
	}
	saved, err := NewSettingsStore(filepath.Join(config.StateDir, "settings.json")).Load()
	if err != nil {
		return err
	}
	if slices.Contains(args, "--config") {
		config.ResolveReasoning()
		return nil
	}
	if info, err := os.Stat(ConfigPath(config.StateDir)); err == nil && info.Mode().IsRegular() {
		config.ResolveReasoning()
		return nil
	}
	values := jsonTextMembers(config)
	for _, key := range slices.Sorted(maps.Keys(saved.Values)) {
		value := saved.Values[key]
		if strings.HasPrefix(key, "interface.") || launchOverrides(key, args) {
			continue
		}
		if key == "provider" && value.Kind() == '"' {
			var text string
			if json.Unmarshal(value, &text) == nil && text == "openai" {
				value = jsonTextString("open_ai")
			}
		}
		values[key] = value.Clone()
	}
	data, err := protocol.Encode(values)
	if err != nil {
		return settingsInvalid("configuration serialization failed")
	}
	fresh := DefaultConfig()
	if err := protocol.Decode(data, &fresh); err != nil {
		return settingsInvalid("saved configuration is invalid")
	}
	*config = fresh
	config.DefaultModelOverride = explicitRoute
	config.ResolveReasoning()
	return nil
}
