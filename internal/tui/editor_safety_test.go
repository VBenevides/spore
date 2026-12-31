package tui

import "testing"

func TestEditorEmptyShiftSelectionMutation(t *testing.T) {
	for _, mutation := range []string{"backspace", "delete", "insert", "paste"} {
		t.Run(mutation, func(t *testing.T) {
			var e Editor
			e.Insert('a')
			e.Right(true)
			if e.HasSelection() {
				t.Fatal("boundary movement selected text")
			}
			switch mutation {
			case "backspace":
				e.Backspace()
			case "delete":
				e.Home(false)
				e.Left(true)
				e.Delete()
			case "insert":
				e.Insert('b')
			case "paste":
				if err := e.InsertPaste("bc"); err != nil {
					t.Fatal(err)
				}
			}
			if _, _, ok := e.Selection(); ok {
				t.Fatal("empty anchor survived mutation")
			}
			if mutation == "insert" && e.Text() != "ab" {
				t.Fatal(e.Text())
			}
			e.Backspace()
			_ = e.InsertPaste("next")
			_ = e.ExpandedText()
		})
	}
}
