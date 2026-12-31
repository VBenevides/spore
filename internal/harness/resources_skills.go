package harness

import (
	"errors"
	"io"
	"io/fs"
	"os"
	"path/filepath"
	"slices"
	"sort"
	"strings"
	"syscall"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/agent"
	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/harness/trust"
	"github.com/VBenevides/spore/internal/policy"
	"github.com/VBenevides/spore/internal/sandbox"
	sporeskills "github.com/VBenevides/spore/skills"
)

const (
	resourceMaxEntries          = 32
	resourceMaxRoots            = 8
	resourceMaxRootCandidates   = 64
	resourceMaxText             = 16_000
	resourceMaxOutput           = 24_000
	resourceMaxFrontmatterBytes = 4_096
	resourceMaxFrontmatterLines = 64
	resourceMaxMentionSkills    = 8
	resourceMaxMentionBodyBytes = 128 * 1024
	resourceNativeSkillRoot     = "skills"
	resourceAuthority           = "host policy remains authoritative; no permissions, commands, network, credentials, or billing are granted"
)

var builtinSkillNames = []string{
	"bug-analysis", "clean-agent-work", "engineering-audit", "format-commit",
	"generate-pdf", "ste-writing", "todo-planner", "todo-solver",
	"update-changelog", "update-docs",
}

var builtinReferencePaths = []string{
	"bug-analysis/references/STE_WRITING.md",
	"clean-agent-work/references/STE_WRITING.md",
	"engineering-audit/references/STE_WRITING.md",
	"engineering-audit/references/ai.md",
	"engineering-audit/references/api.md",
	"engineering-audit/references/arch.md",
	"engineering-audit/references/async.md",
	"engineering-audit/references/backend.md",
	"engineering-audit/references/build.md",
	"engineering-audit/references/cache.md",
	"engineering-audit/references/cfg.md",
	"engineering-audit/references/code.md",
	"engineering-audit/references/conc.md",
	"engineering-audit/references/cost.md",
	"engineering-audit/references/data.md",
	"engineering-audit/references/db.md",
	"engineering-audit/references/dist.md",
	"engineering-audit/references/frontend.md",
	"engineering-audit/references/mem.md",
	"engineering-audit/references/net.md",
	"engineering-audit/references/obs.md",
	"engineering-audit/references/operation-inventory.md",
	"engineering-audit/references/ops.md",
	"engineering-audit/references/pipe.md",
	"engineering-audit/references/rel.md",
	"engineering-audit/references/report-storage.md",
	"engineering-audit/references/report-template.md",
	"engineering-audit/references/res.md",
	"engineering-audit/references/review-workflow.md",
	"engineering-audit/references/scale.md",
	"engineering-audit/references/sec.md",
	"engineering-audit/references/sources.md",
	"engineering-audit/references/test.md",
	"engineering-audit/references/time.md",
	"engineering-audit/references/ui.md",
	"format-commit/references/STE_WRITING.md",
	"generate-pdf/references/default_template.typ",
	"ste-writing/references/OUTPUT_RULES.md",
	"todo-planner/references/STE_WRITING.md",
	"todo-solver/references/commit-and-todo-format.md",
	"todo-solver/references/parallel-subagents.md",
	"todo-solver/references/STE_WRITING.md",
	"update-changelog/references/changelog-format.md",
	"update-changelog/references/STE_WRITING.md",
	"update-docs/references/COMMIT_FORMAT.md",
	"update-docs/references/DIAGRAMS.md",
	"update-docs/references/README.md",
	"update-docs/references/STE_WRITING.md",
}

// Frontmatter is normalized, non-authoritative SKILL.md frontmatter.
type Frontmatter struct {
	Name                   *string `json:"name,omitempty"`
	Description            *string `json:"description,omitempty"`
	DisableModelInvocation bool    `json:"disable_model_invocation"`
}

// Resources discovers and verifies host-selected skill and resource entries.
type Resources struct {
	config Config
	deny   *policy.DenyMatcher
}

// NewResources builds a resource catalog for one configuration.
func NewResources(config Config) *Resources {
	resources := &Resources{config: config}
	if home := os.Getenv("HOME"); home != "" {
		if paths, _ := config.DenyPaths(); len(paths.DenyRead) > 0 {
			if matcher, err := paths.Matcher(home); err == nil {
				resources.deny = matcher
			}
		}
	}
	return resources
}

func resourceDenied(message string) error {
	return &sandbox.Error{Kind: sandbox.KindDenied, Message: message}
}

func resourceIO(err error) error {
	return &sandbox.Error{Kind: sandbox.KindIO, Message: rustIOError(err).Error()}
}

func (r *Resources) denyPath(path string) error {
	if r.deny == nil {
		return nil
	}
	resolved := path
	if !filepath.IsAbs(path) {
		resolved = filepath.Join(r.config.Workspace, path)
	}
	if canonical, err := filepath.EvalSymlinks(resolved); err == nil {
		resolved = canonical
	}
	if denial, denied := r.deny.Check(resolved, policy.Read); denied {
		return resourceDenied("path is permanently denied: " + resolved + " matches " + denial.List + " rule \"" + denial.Rule + "\"")
	}
	return nil
}

func resourceValidName(name string) bool {
	if name == "" || len(name) > 64 {
		return false
	}
	for _, b := range []byte(name) {
		if !isASCIIAlnum(b) && b != '_' && b != '-' {
			return false
		}
	}
	return true
}

func resourceValidDescription(description string) bool {
	if description == "" || len(description) > 256 {
		return false
	}
	for _, r := range description {
		if unicode.IsControl(r) {
			return false
		}
	}
	return true
}

type resolvedResource struct {
	name        string
	kind        ResourceKind
	description string
	path        string
	sha256      string
	text        string
	hasText     bool
	frontmatter *Frontmatter
}

func (r resolvedResource) modelInvocable() bool {
	return r.kind != ResourceSkill || r.frontmatter == nil || !r.frontmatter.DisableModelInvocation
}

// ModelSkillNames returns verified skill names visible to the model.
func (r *Resources) ModelSkillNames() ([]string, error) {
	catalog, err := r.catalog()
	if err != nil {
		return nil, err
	}
	names := []string{}
	for _, entry := range catalog {
		if entry.kind == ResourceSkill && entry.modelInvocable() {
			names = append(names, entry.name)
		}
	}
	return names, nil
}

// SkillPreference returns the effective preference of one skill.
func (r *Resources) SkillPreference(name string) SkillPreference {
	if preference, ok := r.config.Skills[name]; ok {
		return preference
	}
	return SkillPreference{
		Enabled:      true,
		AgentVisible: !slices.Contains(builtinSkillNames, name),
		UserVisible:  true,
	}
}

// SkillMode returns the effective invocation mode of a skill.
func (r *Resources) SkillMode(name string) string {
	preference := r.SkillPreference(name)
	if !preference.Enabled {
		return "inactive"
	}
	if preference.AgentVisible {
		return "agent"
	}
	if preference.UserVisible {
		return "user"
	}
	return "inactive"
}

// SkillSummary is one discovered skill.
type SkillSummary struct {
	Name           string
	Description    string
	Path           string
	ModelInvocable bool
}

// Skills returns active, user-visible skills.
func (r *Resources) Skills() ([]SkillSummary, error) {
	catalog, err := r.catalog()
	if err != nil {
		return nil, err
	}
	result := []SkillSummary{}
	for _, entry := range catalog {
		if entry.kind != ResourceSkill || !entry.hasText {
			continue
		}
		preference := r.SkillPreference(entry.name)
		if !preference.Enabled || !preference.UserVisible {
			continue
		}
		result = append(result, SkillSummary{entry.name, entry.description, entry.path, entry.modelInvocable()})
	}
	return result, nil
}

// SkillInventory returns all verified skills, including inactive ones.
func (r *Resources) SkillInventory() ([]SkillSummary, error) {
	catalog, err := r.catalog()
	if err != nil {
		return nil, err
	}
	result := []SkillSummary{}
	for _, entry := range catalog {
		if entry.kind != ResourceSkill {
			continue
		}
		result = append(result, SkillSummary{entry.name, entry.description, entry.path, entry.modelInvocable()})
	}
	return result, nil
}

func (r *Resources) configuredSkill(entry ResourceEntry) (resolvedResource, error) {
	skill, err := r.readSkill(entry.Path, false, "configured")
	if err != nil {
		return resolvedResource{}, err
	}
	if skill.frontmatter != nil && skill.frontmatter.Name != nil && *skill.frontmatter.Name != entry.Name {
		return resolvedResource{}, resourceDenied("skill frontmatter name must match the host catalog name")
	}
	skill.name = entry.Name
	skill.description = entry.Description
	return skill, nil
}

func (r *Resources) replacesBundledWorkspaceSkill(skill resolvedResource, configuredNativeRoot bool, result []resolvedResource) bool {
	if !slices.Contains(builtinSkillNames, skill.name) || configuredNativeRoot {
		return false
	}
	for _, entry := range r.config.Resources {
		if entry.Name == skill.name {
			return false
		}
	}
	for _, prior := range result {
		if prior.name == skill.name && strings.HasPrefix(filepath.ToSlash(prior.path), "skills") {
			return true
		}
	}
	return false
}

func insertResolvedSkill(result *[]resolvedResource, reserved map[string]struct {
	kind   ResourceKind
	sha256 string
}, skill resolvedResource) error {
	if prior, ok := reserved[skill.name]; ok {
		identical := prior.kind == ResourceSkill && skill.kind == ResourceSkill && prior.sha256 != "" && prior.sha256 == skill.sha256
		if identical {
			return nil
		}
		return resourceDenied("duplicate skill name across catalog or skill roots")
	}
	reserved[skill.name] = struct {
		kind   ResourceKind
		sha256 string
	}{skill.kind, skill.sha256}
	*result = append(*result, skill)
	return nil
}

func (r *Resources) addBuiltinSkills(result *[]resolvedResource, reserved map[string]struct {
	kind   ResourceKind
	sha256 string
}) error {
	for _, name := range builtinSkillNames {
		if _, ok := reserved[name]; ok {
			continue
		}
		local := filepath.Join(r.config.StateDir, "skills", name, "SKILL.md")
		parentInfo, parentErr := os.Lstat(filepath.Dir(local))
		linkedParent := parentErr == nil && parentInfo.Mode()&os.ModeSymlink != 0
		_, localErr := os.Lstat(local)
		localExists := localErr == nil || (errors.Is(localErr, fs.ErrNotExist) && linkedParent)
		if localErr != nil && !errors.Is(localErr, fs.ErrNotExist) {
			return resourceIO(localErr)
		}
		if localExists {
			skill, err := r.discoveredSkill(local, "global")
			if err != nil {
				return err
			}
			if err := insertResolvedSkill(result, reserved, skill); err != nil {
				return err
			}
			continue
		}
		source, err := sporeskills.Files.ReadFile(name + "/SKILL.md")
		if err != nil {
			return resourceDenied("bundled skill is missing")
		}
		digest := sha256Hex(source)
		skill, err := r.parseSkill("builtin/"+name+"/SKILL.md", string(source), true, digest)
		if err != nil {
			return err
		}
		if err := insertResolvedSkill(result, reserved, skill); err != nil {
			return err
		}
	}
	return nil
}

func (r *Resources) addGlobalSkills(roots *int, configuredNativeRoot bool, result *[]resolvedResource, reserved map[string]struct {
	kind   ResourceKind
	sha256 string
}) error {
	root, ok, err := r.globalRoot()
	if err != nil || !ok {
		return err
	}
	*roots++
	if *roots > resourceMaxRoots {
		return resourceDenied("resource catalog exceeds 8 skill roots")
	}
	candidates, err := scanCandidates(root)
	if err != nil {
		return err
	}
	for _, relative := range candidates {
		path := filepath.Join(root, relative)
		skill, err := r.discoveredSkill(path, "global")
		if err != nil {
			return err
		}
		if r.replacesBundledWorkspaceSkill(skill, configuredNativeRoot, *result) {
			kept := (*result)[:0]
			for _, prior := range *result {
				if prior.name != skill.name {
					kept = append(kept, prior)
				}
			}
			*result = kept
			delete(reserved, skill.name)
		}
		if err := insertResolvedSkill(result, reserved, skill); err != nil {
			return err
		}
	}
	return nil
}

func (r *Resources) restrictSkillInvocation(result []resolvedResource) {
	for index := range result {
		if result[index].kind == ResourceSkill && r.SkillMode(result[index].name) != "agent" {
			if result[index].frontmatter == nil {
				result[index].frontmatter = &Frontmatter{}
			}
			result[index].frontmatter.DisableModelInvocation = true
		}
	}
}

func (r *Resources) addNativeSkills(roots *int, configuredNativeRoot bool, result *[]resolvedResource, reserved map[string]struct {
	kind   ResourceKind
	sha256 string
}) error {
	if configuredNativeRoot {
		return nil
	}
	root, ok, err := r.nativeRoot()
	if err != nil || !ok {
		return err
	}
	*roots++
	if *roots > resourceMaxRoots {
		return resourceDenied("resource catalog exceeds 8 skill roots")
	}
	paths, err := r.scanRoot(root)
	if err != nil {
		return err
	}
	for _, path := range paths {
		skill, err := r.discoveredSkill(path, "native")
		if err != nil {
			return err
		}
		if err := insertResolvedSkill(result, reserved, skill); err != nil {
			return err
		}
	}
	return nil
}

func (r *Resources) catalog() ([]resolvedResource, error) {
	if err := ValidateResources(r.config.Resources); err != nil {
		return nil, resourceDenied(err.Error())
	}
	reserved := map[string]struct {
		kind   ResourceKind
		sha256 string
	}{}
	for _, entry := range r.config.Resources {
		reserved[entry.Name] = struct {
			kind   ResourceKind
			sha256 string
		}{entry.Kind, ""}
	}
	result := []resolvedResource{}
	roots := 0
	configuredNativeRoot := false
	for _, entry := range r.config.Resources {
		switch entry.Kind {
		case ResourceSkillRoot:
			roots++
			if roots > resourceMaxRoots {
				return nil, resourceDenied("resource catalog exceeds 8 skill roots")
			}
			if entry.Path == resourceNativeSkillRoot {
				configuredNativeRoot = true
			}
			paths, err := r.discover(entry.Path)
			if err != nil {
				return nil, err
			}
			for _, path := range paths {
				skill, err := r.readSkill(path, true, "configured")
				if err != nil {
					return nil, err
				}
				if err := insertResolvedSkill(&result, reserved, skill); err != nil {
					return nil, err
				}
			}
		case ResourceSkill:
			skill, err := r.configuredSkill(entry)
			if err != nil {
				return nil, err
			}
			result = append(result, skill)
		case ResourcePrompt, ResourceReference:
			result = append(result, resolvedResource{name: entry.Name, kind: entry.Kind, description: entry.Description, path: entry.Path})
		}
	}
	if err := r.addNativeSkills(&roots, configuredNativeRoot, &result, reserved); err != nil {
		return nil, err
	}
	if err := r.addGlobalSkills(&roots, configuredNativeRoot, &result, reserved); err != nil {
		return nil, err
	}
	if len(result) > resourceMaxEntries {
		return nil, resourceDenied("resolved resource and skill catalog exceeds 32 entries")
	}
	if err := r.addBuiltinSkills(&result, reserved); err != nil {
		return nil, err
	}
	r.restrictSkillInvocation(result)
	for index := range result {
		result[index].description = agent.ShortDescription(result[index].description)
	}
	sort.SliceStable(result, func(i, j int) bool { return result[i].name < result[j].name })
	return result, nil
}

func (r *Resources) discoveredSkill(path, trustTag string) (resolvedResource, error) {
	var bundledName string
	parentName := filepath.Base(filepath.Dir(path))
	if slices.Contains(builtinSkillNames, parentName) {
		bundledName = parentName
	}
	skill, err := r.readSkill(path, true, trustTag)
	if err == nil && trustTag == "global" && bundledName != "" && bundledName != skill.name {
		err = resourceDenied("local bundled skill name must match its directory")
	}
	if err == nil {
		return skill, nil
	}
	name := filepath.Base(filepath.Dir(path))
	if !resourceValidName(name) {
		return resolvedResource{}, resourceDenied("invalid discovered skill path")
	}
	return resolvedResource{
		name:        name,
		kind:        ResourceSkill,
		description: "Unavailable: " + err.Error(),
		path:        path,
		frontmatter: &Frontmatter{DisableModelInvocation: true},
	}, nil
}

func (r *Resources) resolvedFromBytes(path string, data []byte, digest string, discovered bool) (resolvedResource, error) {
	if len(data) > resourceMaxText {
		return resolvedResource{}, resourceDenied("resource exceeds 16000-byte limit")
	}
	if !utf8.Valid(data) {
		return resolvedResource{}, resourceDenied("resource must be UTF-8")
	}
	return r.parseSkill(path, string(data), discovered, digest)
}

func (r *Resources) readSkill(path string, discovered bool, trustTag string) (resolvedResource, error) {
	if err := r.denyPath(path); err != nil {
		return resolvedResource{}, err
	}
	switch trustTag {
	case "configured":
		_, data, digest, err := trust.ApprovedBytes(r.config.Workspace, path, r.config.ProjectTrust)
		if err != nil {
			if errors.Is(err, fs.ErrPermission) {
				return resolvedResource{}, resourceDenied(err.Error())
			}
			return resolvedResource{}, resourceIO(err)
		}
		return r.resolvedFromBytes(path, data, digest, discovered)
	case "native":
		_, data, digest, err := r.nativeBytes(path)
		if err != nil {
			return resolvedResource{}, err
		}
		return r.resolvedFromBytes(path, data, digest, discovered)
	case "global":
		_, data, digest, err := r.globalBytes(path)
		if err != nil {
			return resolvedResource{}, err
		}
		return r.resolvedFromBytes(path, data, digest, discovered)
	}
	return resolvedResource{}, resourceDenied("invalid skill trust")
}

func (r *Resources) parseSkill(path, source string, discovered bool, digest string) (resolvedResource, error) {
	if len(source) > resourceMaxText {
		return resolvedResource{}, resourceDenied("resource exceeds 16000-byte limit")
	}
	if strings.ContainsRune(source, 0) {
		return resolvedResource{}, resourceDenied("resource contains NUL")
	}
	frontmatterText, body, err := splitSkillFrontmatter(source)
	if err != nil {
		return resolvedResource{}, resourceDenied("invalid SKILL.md frontmatter: " + err.Error())
	}
	var frontmatter *Frontmatter
	if frontmatterText != nil {
		parsed, err := parseSkillFrontmatter(*frontmatterText)
		if err != nil {
			return resolvedResource{}, resourceDenied("invalid SKILL.md frontmatter: " + err.Error())
		}
		frontmatter = &parsed
	}
	if frontmatter != nil {
		if frontmatter.Name != nil && !resourceValidName(*frontmatter.Name) {
			return resolvedResource{}, resourceDenied("invalid skill frontmatter name")
		}
		if frontmatter.Description != nil && !resourceValidDescription(*frontmatter.Description) {
			return resolvedResource{}, resourceDenied("invalid skill frontmatter description")
		}
	}
	name, description := "", ""
	if discovered {
		if frontmatter == nil {
			return resolvedResource{}, resourceDenied("discovered skill requires SKILL.md frontmatter")
		}
		if frontmatter.Name == nil {
			return resolvedResource{}, resourceDenied("discovered skill requires a frontmatter name")
		}
		if frontmatter.Description == nil {
			return resolvedResource{}, resourceDenied("discovered skill requires a frontmatter description")
		}
		name = *frontmatter.Name
		description = *frontmatter.Description
	}
	return resolvedResource{
		name: name, kind: ResourceSkill, description: description,
		path: path, sha256: digest, text: body, hasText: true, frontmatter: frontmatter,
	}, nil
}

func (r *Resources) nativeRoot() (string, bool, error) {
	workspace, err := filepath.EvalSymlinks(r.config.Workspace)
	if err != nil {
		return "", false, resourceIO(err)
	}
	workspace, err = filepath.Abs(workspace)
	if err != nil {
		return "", false, resourceIO(err)
	}
	path := filepath.Join(workspace, resourceNativeSkillRoot)
	info, err := os.Lstat(path)
	if errors.Is(err, fs.ErrNotExist) {
		return "", false, nil
	}
	if err != nil {
		return "", false, resourceIO(err)
	}
	if info.Mode()&os.ModeSymlink != 0 || !info.IsDir() {
		return "", false, resourceDenied("native skill root must be a non-symlink directory")
	}
	return resourceNativeSkillRoot, true, nil
}

func (r *Resources) nativeBytes(path string) (string, []byte, string, error) {
	relative := filepath.ToSlash(path)
	if !nativeSkillPath(relative) {
		return "", nil, "", resourceDenied("native skill path is invalid")
	}
	workspace, err := filepath.EvalSymlinks(r.config.Workspace)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	workspace, err = filepath.Abs(workspace)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	root := filepath.Join(workspace, resourceNativeSkillRoot)
	rootInfo, err := os.Lstat(root)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if rootInfo.Mode()&os.ModeSymlink != 0 || !rootInfo.IsDir() {
		return "", nil, "", resourceDenied("native skill root must be a non-symlink directory")
	}
	root, err = filepath.EvalSymlinks(root)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if !pathWithin(root, workspace) {
		return "", nil, "", resourceDenied("native skill root escaped the workspace")
	}
	full := workspace
	for _, part := range strings.Split(relative, "/") {
		if part == "" || part == "." || part == ".." {
			return "", nil, "", resourceDenied("native skill path is invalid")
		}
		full = filepath.Join(full, part)
		info, err := os.Lstat(full)
		if err != nil {
			return "", nil, "", resourceIO(err)
		}
		if info.Mode()&os.ModeSymlink != 0 {
			return "", nil, "", resourceDenied("native skill cannot use symlinks")
		}
	}
	canonical, err := filepath.EvalSymlinks(full)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if !pathWithin(canonical, root) {
		return "", nil, "", resourceDenied("native skill escaped the workspace")
	}
	file, err := os.OpenFile(full, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	defer cleanup.Close(file)
	info, err := file.Stat()
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if !info.Mode().IsRegular() {
		return "", nil, "", resourceDenied("native skill must be a regular file")
	}
	size := info.Size()
	if size > resourceMaxText {
		return "", nil, "", resourceDenied("resource exceeds 16000-byte limit")
	}
	data, err := io.ReadAll(io.LimitReader(file, size+1))
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if int64(len(data)) != size {
		return "", nil, "", resourceDenied("native skill changed during verification")
	}
	return canonical, data, sha256Hex(data), nil
}

func (r *Resources) globalRoot() (string, bool, error) {
	state := r.config.StateDir
	info, err := os.Lstat(state)
	if errors.Is(err, fs.ErrNotExist) {
		return "", false, nil
	}
	if err != nil {
		return "", false, resourceIO(err)
	}
	if err := ownerOnlyDirectory(info, "global skill state directory"); err != nil {
		return "", false, err
	}
	state, err = filepath.EvalSymlinks(state)
	if err != nil {
		return "", false, resourceIO(err)
	}
	root := filepath.Join(state, resourceNativeSkillRoot)
	info, err = os.Lstat(root)
	if errors.Is(err, fs.ErrNotExist) {
		return "", false, nil
	}
	if err != nil {
		return "", false, resourceIO(err)
	}
	if err := ownerOnlyDirectory(info, "global skill root"); err != nil {
		return "", false, err
	}
	root, err = filepath.EvalSymlinks(root)
	if err != nil {
		return "", false, resourceIO(err)
	}
	if !pathWithin(root, state) {
		return "", false, resourceDenied("global skill root escaped the state directory")
	}
	return root, true, nil
}

func (r *Resources) globalBytes(path string) (string, []byte, string, error) {
	state := r.config.StateDir
	info, err := os.Lstat(state)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if err := ownerOnlyDirectory(info, "global skill state directory"); err != nil {
		return "", nil, "", err
	}
	state, err = filepath.EvalSymlinks(state)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	root := filepath.Join(state, resourceNativeSkillRoot)
	info, err = os.Lstat(root)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if err := ownerOnlyDirectory(info, "global skill root"); err != nil {
		return "", nil, "", err
	}
	root, err = filepath.EvalSymlinks(root)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if !pathWithin(root, state) {
		return "", nil, "", resourceDenied("global skill root escaped the state directory")
	}
	relative, err := filepath.Rel(root, path)
	if err != nil || !globalSkillPath(filepath.ToSlash(relative)) {
		return "", nil, "", resourceDenied("global skill path is invalid")
	}
	full := root
	for _, part := range strings.Split(filepath.ToSlash(relative), "/") {
		full = filepath.Join(full, part)
		info, err := os.Lstat(full)
		if err != nil {
			return "", nil, "", resourceIO(err)
		}
		if info.Mode()&os.ModeSymlink != 0 {
			return "", nil, "", resourceDenied("global skill cannot use symlinks")
		}
	}
	canonical, err := filepath.EvalSymlinks(full)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if !pathWithin(canonical, root) {
		return "", nil, "", resourceDenied("global skill escaped the state directory")
	}
	file, err := os.OpenFile(full, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	defer cleanup.Close(file)
	info, err = file.Stat()
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if err := ownerOnlyFile(info); err != nil {
		return "", nil, "", err
	}
	size := info.Size()
	if size > resourceMaxText {
		return "", nil, "", resourceDenied("resource exceeds 16000-byte limit")
	}
	data, err := io.ReadAll(io.LimitReader(file, size+1))
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if int64(len(data)) != size {
		return "", nil, "", resourceDenied("global skill changed during verification")
	}
	return canonical, data, sha256Hex(data), nil
}

func (r *Resources) discover(root string) ([]string, error) {
	workspace, err := filepath.EvalSymlinks(r.config.Workspace)
	if err != nil {
		return nil, resourceIO(err)
	}
	workspace, err = filepath.Abs(workspace)
	if err != nil {
		return nil, resourceIO(err)
	}
	candidates, err := r.scanRoot(root)
	if err != nil {
		return nil, err
	}
	filtered := []string{}
	for _, path := range candidates {
		for _, approval := range r.config.ProjectTrust {
			if approval.ProjectRoot == workspace && approval.Configuration == path {
				filtered = append(filtered, path)
				break
			}
		}
	}
	return filtered, nil
}

func (r *Resources) scanRoot(root string) ([]string, error) {
	workspace, err := filepath.EvalSymlinks(r.config.Workspace)
	if err != nil {
		return nil, resourceIO(err)
	}
	workspace, err = filepath.Abs(workspace)
	if err != nil {
		return nil, resourceIO(err)
	}
	rootPath := filepath.Join(workspace, root)
	info, err := os.Lstat(rootPath)
	if err != nil {
		return nil, resourceIO(err)
	}
	if info.Mode()&os.ModeSymlink != 0 || !info.IsDir() {
		return nil, resourceDenied("skill root must be a non-symlink directory")
	}
	canonical, err := filepath.EvalSymlinks(rootPath)
	if err != nil {
		return nil, resourceIO(err)
	}
	if !pathWithin(canonical, workspace) {
		return nil, resourceDenied("skill root escaped the workspace")
	}
	candidates, err := scanCandidates(rootPath)
	if err != nil {
		return nil, err
	}
	result := []string{}
	for _, relative := range candidates {
		result = append(result, filepath.Join(root, relative))
	}
	return result, nil
}

func scanCandidates(root string) ([]string, error) {
	paths := []string{}
	regular, err := regularNoFollow(filepath.Join(root, "SKILL.md"))
	if err != nil {
		return nil, err
	}
	if regular {
		paths = append(paths, "SKILL.md")
	}
	file, err := os.Open(root)
	if err != nil {
		return nil, resourceIO(err)
	}
	entries, err := file.ReadDir(-1)
	cleanup.Close(file)
	if err != nil {
		return nil, resourceIO(err)
	}
	scanned := 0
	for _, entry := range entries {
		scanned++
		if scanned > resourceMaxRootCandidates {
			return nil, resourceDenied("skill root exceeds 64 scanned entries")
		}
		info, err := os.Lstat(filepath.Join(root, entry.Name()))
		if err != nil {
			return nil, resourceIO(err)
		}
		if info.Mode()&os.ModeSymlink != 0 || !info.IsDir() {
			continue
		}
		if !utf8.ValidString(entry.Name()) {
			continue
		}
		regular, err := regularNoFollow(filepath.Join(root, entry.Name(), "SKILL.md"))
		if err != nil {
			return nil, err
		}
		if regular {
			paths = append(paths, entry.Name()+"/SKILL.md")
		}
	}
	sort.Strings(paths)
	paths = slices.Compact(paths)
	if len(paths) > resourceMaxRootCandidates {
		return nil, resourceDenied("skill root exceeds 64 skill candidates")
	}
	return paths, nil
}

func regularNoFollow(path string) (bool, error) {
	info, err := os.Lstat(path)
	if errors.Is(err, fs.ErrNotExist) {
		return false, nil
	}
	if err != nil {
		return false, resourceIO(err)
	}
	return info.Mode()&os.ModeSymlink == 0 && info.Mode().IsRegular(), nil
}

func nativeSkillPath(path string) bool {
	if !strings.HasPrefix(path, resourceNativeSkillRoot+"/") {
		return false
	}
	parts := strings.Split(path, "/")
	if len(parts) != 2 && len(parts) != 3 {
		return false
	}
	if parts[len(parts)-1] != "SKILL.md" {
		return false
	}
	for _, part := range parts {
		if part == "" || part == "." || part == ".." {
			return false
		}
	}
	return true
}

func globalSkillPath(path string) bool {
	parts := strings.Split(path, "/")
	if len(parts) == 1 {
		return parts[0] == "SKILL.md"
	}
	if len(parts) == 2 {
		return parts[0] != "" && parts[0] != "." && parts[0] != ".." && utf8.ValidString(parts[0]) && parts[1] == "SKILL.md"
	}
	return false
}

func ownerOnlyDirectory(info os.FileInfo, label string) error {
	if info.Mode()&os.ModeSymlink != 0 || !info.IsDir() {
		return resourceDenied(label + " must be a non-symlink directory")
	}
	if info.Mode().Perm()&0o077 != 0 {
		return resourceDenied(label + " must be owner-only")
	}
	return nil
}

func ownerOnlyFile(info os.FileInfo) error {
	if !info.Mode().IsRegular() {
		return resourceDenied("global skill must be a regular file")
	}
	if info.Mode().Perm()&0o077 != 0 {
		return resourceDenied("global skill file must be owner-only")
	}
	return nil
}

func pathWithin(path, root string) bool {
	if path == root {
		return true
	}
	if !strings.HasSuffix(root, "/") {
		root += "/"
	}
	return strings.HasPrefix(path, root)
}

func splitSkillFrontmatter(source string) (*string, string, error) {
	var rest string
	switch {
	case strings.HasPrefix(source, "---\n"):
		rest = source[4:]
	case strings.HasPrefix(source, "---\r\n"):
		rest = source[5:]
	default:
		return nil, source, nil
	}
	offset := 0
	lines := 0
	for len(rest) > 0 {
		newline := strings.IndexByte(rest[offset:], '\n')
		var line string
		if newline < 0 {
			line = rest[offset:]
		} else {
			line = rest[offset : offset+newline+1]
		}
		content := strings.TrimSuffix(line, "\n")
		content = strings.TrimSuffix(content, "\r")
		if content == "---" {
			before := rest[:offset]
			afterStart := offset + len(line)
			after := ""
			if afterStart <= len(rest) {
				after = rest[afterStart:]
			}
			return &before, after, nil
		}
		offset += len(line)
		lines++
		if offset > resourceMaxFrontmatterBytes || lines > resourceMaxFrontmatterLines {
			return nil, "", errors.New("frontmatter exceeds 4096 bytes or 64 lines")
		}
		if newline < 0 {
			break
		}
	}
	return nil, "", errors.New("frontmatter is not terminated")
}

func parseSkillFlag(value string) (bool, error) {
	switch strings.ToLower(value) {
	case "true":
		return true, nil
	case "false":
		return false, nil
	}
	return false, errors.New("disable-model-invocation must be true or false")
}

func frontmatterField(line string) (string, string, bool, error) {
	if line == "" || strings.HasPrefix(strings.TrimLeft(line, " \t"), "#") || strings.HasPrefix(line, " ") || strings.HasPrefix(line, "\t") {
		return "", "", false, nil
	}
	key, value, found := strings.Cut(line, ":")
	if !found {
		return "", "", false, errors.New("frontmatter fields must use key: value")
	}
	key = strings.TrimSpace(key)
	if key == "" || strings.ContainsFunc(key, unicode.IsSpace) {
		return "", "", false, errors.New("invalid frontmatter key")
	}
	return key, value, true, nil
}

func parseSkillFrontmatter(source string) (Frontmatter, error) {
	frontmatter := Frontmatter{}
	seen := map[string]bool{}
	lines := strings.Split(source, "\n")
	for _, raw := range lines {
		line := strings.TrimSuffix(raw, "\r")
		key, value, ok, err := frontmatterField(line)
		if err != nil {
			return Frontmatter{}, err
		}
		if !ok {
			continue
		}
		if key != "name" && key != "description" && key != "disable-model-invocation" {
			continue
		}
		if seen[key] {
			return Frontmatter{}, errors.New("duplicate frontmatter key")
		}
		seen[key] = true
		scalar, err := frontmatterScalar(value)
		if err != nil {
			return Frontmatter{}, err
		}
		switch key {
		case "name":
			text := scalar
			frontmatter.Name = &text
		case "description":
			text := scalar
			frontmatter.Description = &text
		default:
			flag, err := parseSkillFlag(scalar)
			if err != nil {
				return Frontmatter{}, err
			}
			frontmatter.DisableModelInvocation = flag
		}
	}
	return frontmatter, nil
}

func frontmatterScalar(value string) (string, error) {
	value = strings.TrimSpace(value)
	if value == "" || value == "|" || value == ">" {
		return "", errors.New("frontmatter values must be nonempty scalars")
	}
	if len(value) >= 2 && strings.HasPrefix(value, `"`) && strings.HasSuffix(value, `"`) {
		return value[1 : len(value)-1], nil
	}
	if len(value) >= 2 && strings.HasPrefix(value, "'") && strings.HasSuffix(value, "'") {
		return value[1 : len(value)-1], nil
	}
	if strings.HasPrefix(value, `"`) || strings.HasPrefix(value, "'") {
		return "", errors.New("unterminated quoted frontmatter value")
	}
	return value, nil
}

// ReferenceSource returns one bundled reference for a skill.
func (r *Resources) referenceSource(entry resolvedResource, relative string) (string, error) {
	if strings.HasPrefix(entry.path, "builtin") {
		key := entry.name + "/" + relative
		if !slices.Contains(builtinReferencePaths, key) {
			return "", resourceDenied("required bundled skill reference is missing")
		}
		data, err := sporeskills.Files.ReadFile(key)
		if err != nil {
			return "", resourceDenied("required bundled skill reference is missing")
		}
		return string(data), nil
	}
	if entry.kind != ResourceSkill {
		return "", resourceDenied("resource reference is unavailable")
	}
	if strings.HasPrefix(entry.path, resourceNativeSkillRoot+"/") {
		target := filepath.Join(filepath.Dir(entry.path), relative)
		directory := filepath.Dir(entry.path)
		_, data, _, err := r.nativeReferenceBytes(target, directory)
		if err != nil {
			return "", err
		}
		return string(data), nil
	}
	if filepath.IsAbs(entry.path) {
		// Global skill paths are absolute values below the state skills root.
		target := filepath.Join(filepath.Dir(entry.path), relative)
		directory := filepath.Dir(entry.path)
		_, data, _, err := r.globalReferenceBytes(target, directory)
		if err != nil {
			return "", err
		}
		return string(data), nil
	}
	target := filepath.Join(filepath.Dir(entry.path), relative)
	_, data, _, err := trust.ApprovedBytes(r.config.Workspace, target, r.config.ProjectTrust)
	if err != nil {
		if errors.Is(err, fs.ErrPermission) {
			return "", resourceDenied(err.Error())
		}
		return "", resourceIO(err)
	}
	if len(data) > resourceMaxText {
		return "", resourceDenied("resource exceeds 16000-byte limit")
	}
	return string(data), nil
}

func literalReferencePath(path string) bool {
	parts := strings.Split(path, "/")
	if len(parts) < 1 || len(parts) > 8 || path == "" || strings.Contains(path, "\\") || strings.ContainsFunc(path, unicode.IsControl) {
		return false
	}
	if parts[len(parts)-1] == "SKILL.md" {
		return false
	}
	for _, part := range parts {
		if part == "" || part == "." || part == ".." || !utf8.ValidString(part) {
			return false
		}
	}
	return true
}

func (r *Resources) nativeReferenceBytes(path, directory string) (string, []byte, string, error) {
	skillPath := filepath.ToSlash(filepath.Join(directory, "SKILL.md"))
	relative, err := filepath.Rel(directory, path)
	if err != nil || !nativeSkillPath(skillPath) || !literalReferencePath(filepath.ToSlash(relative)) {
		return "", nil, "", resourceDenied("native skill path is invalid")
	}
	workspace, err := filepath.EvalSymlinks(r.config.Workspace)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	workspace, err = filepath.Abs(workspace)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	root := filepath.Join(workspace, resourceNativeSkillRoot)
	rootInfo, err := os.Lstat(root)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if rootInfo.Mode()&os.ModeSymlink != 0 || !rootInfo.IsDir() {
		return "", nil, "", resourceDenied("native skill root must be a non-symlink directory")
	}
	root, err = filepath.EvalSymlinks(root)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if !pathWithin(root, workspace) {
		return "", nil, "", resourceDenied("native skill root escaped the workspace")
	}
	full := workspace
	for _, part := range strings.Split(filepath.ToSlash(filepath.Join(filepath.Dir(skillPath), filepath.Dir(relative), filepath.Base(relative))), "/") {
		full = filepath.Join(full, part)
		info, err := os.Lstat(full)
		if err != nil {
			return "", nil, "", resourceIO(err)
		}
		if info.Mode()&os.ModeSymlink != 0 {
			return "", nil, "", resourceDenied("native skill cannot use symlinks")
		}
	}
	canonical, err := filepath.EvalSymlinks(full)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if !pathWithin(canonical, root) {
		return "", nil, "", resourceDenied("native skill escaped the workspace")
	}
	file, err := os.OpenFile(full, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	defer cleanup.Close(file)
	info, err := file.Stat()
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if !info.Mode().IsRegular() {
		return "", nil, "", resourceDenied("native skill must be a regular file")
	}
	size := info.Size()
	if size > resourceMaxText {
		return "", nil, "", resourceDenied("resource exceeds 16000-byte limit")
	}
	data, err := io.ReadAll(io.LimitReader(file, size+1))
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if int64(len(data)) != size {
		return "", nil, "", resourceDenied("native skill changed during verification")
	}
	return canonical, data, sha256Hex(data), nil
}

func (r *Resources) globalReferenceBytes(path, directory string) (string, []byte, string, error) {
	state := r.config.StateDir
	info, err := os.Lstat(state)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if err := ownerOnlyDirectory(info, "global skill state directory"); err != nil {
		return "", nil, "", err
	}
	state, err = filepath.EvalSymlinks(state)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	root := filepath.Join(state, resourceNativeSkillRoot)
	info, err = os.Lstat(root)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if err := ownerOnlyDirectory(info, "global skill root"); err != nil {
		return "", nil, "", err
	}
	root, err = filepath.EvalSymlinks(root)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if !pathWithin(root, state) {
		return "", nil, "", resourceDenied("global skill root escaped the state directory")
	}
	skill, err := filepath.Rel(root, filepath.Join(directory, "SKILL.md"))
	if err != nil || !globalSkillPath(filepath.ToSlash(skill)) {
		return "", nil, "", resourceDenied("global reference root is invalid")
	}
	reference, err := filepath.Rel(directory, path)
	if err != nil || !literalReferencePath(filepath.ToSlash(reference)) {
		return "", nil, "", resourceDenied("global reference path is invalid")
	}
	relative, err := filepath.Rel(root, path)
	if err != nil {
		return "", nil, "", resourceDenied("global skill path is invalid")
	}
	full := root
	for _, part := range strings.Split(filepath.ToSlash(relative), "/") {
		full = filepath.Join(full, part)
		info, err := os.Lstat(full)
		if err != nil {
			return "", nil, "", resourceIO(err)
		}
		if info.Mode()&os.ModeSymlink != 0 {
			return "", nil, "", resourceDenied("global skill cannot use symlinks")
		}
	}
	canonical, err := filepath.EvalSymlinks(full)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if !pathWithin(canonical, root) {
		return "", nil, "", resourceDenied("global skill escaped the state directory")
	}
	file, err := os.OpenFile(full, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	defer cleanup.Close(file)
	info, err = file.Stat()
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if err := ownerOnlyFile(info); err != nil {
		return "", nil, "", err
	}
	size := info.Size()
	if size > resourceMaxText {
		return "", nil, "", resourceDenied("resource exceeds 16000-byte limit")
	}
	data, err := io.ReadAll(io.LimitReader(file, size+1))
	if err != nil {
		return "", nil, "", resourceIO(err)
	}
	if int64(len(data)) != size {
		return "", nil, "", resourceDenied("global skill changed during verification")
	}
	return canonical, data, sha256Hex(data), nil
}
