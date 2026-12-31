//go:build !linux

package secrets

type stamp struct{}

type scan struct {
	collector
	reads       int
	excluded    string
	known, seen map[string]seenFile
}

// folders fails closed where the safe walk is not available.
func (*scan) folders(string, []string) error { return errRefused }
