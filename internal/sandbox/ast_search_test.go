package sandbox

import (
	"context"
	"testing"
)

func TestASTSearchNeedsParser(t *testing.T) {
	saved := astExecutablePaths
	astExecutablePaths = []string{"/nonexistent/spore-ast-grep"}
	defer func() { astExecutablePaths = saved }()
	profile := &Profile{Workspace: t.TempDir()}
	_, err := astSearch(profile, astRequest{Path: ".", Pattern: "a", Language: "go", Limit: 1}, context.Background(), context.Background())
	if err == nil || err.Error() != "execution failed: AST search requires a host-installed ast-grep executable; none was found in trusted system paths" {
		t.Fatal(err)
	}
}
