package sandbox

import (
	"io/fs"
	"os"
)

// WalkUnignored visits the entries below root in name order, each directory
// before its content. It applies the .ignore, .gitignore and Git exclude rules
// inside root. It does not follow symbolic links. When visit returns false for a
// directory, its content is skipped.
func WalkUnignored(root string, visit func(path string, entry fs.DirEntry) (bool, error)) error {
	var walk func(directory string, parent *ignoreScope) error
	walk = func(directory string, parent *ignoreScope) error {
		entries, err := os.ReadDir(directory)
		if err != nil {
			return err
		}
		names := make(map[string]bool, 3)
		for _, entry := range entries {
			switch name := entry.Name(); name {
			case ".ignore", ".gitignore", ".git":
				names[name] = true
			}
		}
		scope := newIgnoreScope(parent, directory, names)
		for _, entry := range entries {
			path := join(directory, entry.Name())
			if scope.ignored(path, entry.IsDir()) {
				continue
			}
			descend, err := visit(path, entry)
			if err != nil {
				return err
			}
			if descend && entry.IsDir() {
				if err := walk(path, scope); err != nil {
					return err
				}
			}
		}
		return nil
	}
	return walk(root, nil)
}
