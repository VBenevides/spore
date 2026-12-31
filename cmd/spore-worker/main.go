// Command spore-worker starts a standalone sandbox worker.
package main

import (
	"fmt"
	"os"

	"github.com/VBenevides/spore/internal/documents"
	"github.com/VBenevides/spore/internal/sandbox"
)

func main() {
	// Start the parser before any credential or host setup.
	if len(os.Args) > 1 && os.Args[1] == "--document-worker" {
		os.Exit(documents.Main(os.Args[1:]))
	}
	if err := sandbox.WorkerMain(); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
