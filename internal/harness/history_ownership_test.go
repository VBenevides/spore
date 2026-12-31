package harness

import (
	"encoding/json/jsontext"
	"fmt"
	"sync"
	"testing"
)

func TestHistoryConcurrentOwnedAppendAndReaders(t *testing.T) {
	session, _ := idleSession(t, said("user", "original"))
	var workers sync.WaitGroup
	for range 4 {
		workers.Go(func() {
			for range 100 {
				history, err := session.History()
				if err != nil {
					t.Error(err)
					return
				}
				if len(history) == 0 || history[0].Text != "original" {
					t.Error("inconsistent history")
					return
				}
				history[0].Text = "caller mutation"
			}
		})
	}
	workers.Go(func() {
		for index := range 40 {
			if err := session.Append(jsontext.Value(said("assistant", fmt.Sprintf("answer %d", index)))); err != nil {
				t.Error(err)
				return
			}
		}
	})
	workers.Wait()
	history, err := session.History()
	must(t, err)
	if len(history) != 41 || history[0].Text != "original" {
		t.Fatal("history changed", len(history))
	}
}
