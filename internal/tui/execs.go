package tui

import "strings"

const MaxExecBlocks = 16

// ExecPage identifies a session and page a reader-owned shell block belongs to.
type ExecPage struct {
	Session *string
	Index   int
}

type pendingExecOrigin struct {
	command string
	origin  execOrigin
}
type execOrigin struct {
	page       *ExecPage
	submission uint64
	anchor     uint64
	after      int
}
type ExecBlock struct {
	ID         string
	Text       string
	Page       *ExecPage
	Submission uint64
	Anchor     uint64
	After      int
}

func (s *ClientState) viewPage() *ExecPage {
	if !s.pageSelected() {
		return nil
	}
	index := s.pager().Index
	if index == nil {
		return nil
	}
	return &ExecPage{Session: copyStringPointer(s.pager().Session), Index: int(*index)}
}
func execPageMatches(a, b *ExecPage) bool {
	if a == nil || b == nil {
		return a == nil && b == nil
	}
	return a.Index == b.Index && sameOptionalString(a.Session, b.Session)
}
func (s *ClientState) viewExecs() []ExecBlock {
	page := s.viewPage()
	submission := s.Submissions
	var result []ExecBlock
	for _, block := range s.Execs {
		if block.Page != nil {
			if execPageMatches(block.Page, page) {
				result = append(result, block)
			}
		} else if page == nil && block.Submission == submission {
			result = append(result, block)
		}
	}
	return result
}
func (s *ClientState) execOrigin() execOrigin {
	blocks := s.sectionBlocks()
	anchor := uint64(0)
	if len(blocks) > 0 {
		anchor = blocks[len(blocks)-1].Content
	}
	return execOrigin{page: s.viewPage(), submission: s.Submissions, anchor: anchor, after: len(blocks)}
}
func (s *ClientState) SubmitExec(command string) {
	s.PendingExecOrigins = append(s.PendingExecOrigins, pendingExecOrigin{command: command, origin: s.execOrigin()})
}
func (s *ClientState) StartExec(id, command string) {
	origin := s.execOrigin()
	for i, pending := range s.PendingExecOrigins {
		if pending.command == command {
			origin = pending.origin
			s.PendingExecOrigins = append(s.PendingExecOrigins[:i], s.PendingExecOrigins[i+1:]...)
			break
		}
	}
	if len(s.Execs) >= MaxExecBlocks {
		s.Execs = s.Execs[1:]
	}
	s.Execs = append(s.Execs, ExecBlock{ID: id, Text: "exec $ " + command + "\n· running", Page: origin.page, Submission: origin.submission, Anchor: origin.anchor, After: origin.after})
}
func (s *ClientState) FinishExec(id, output string, isError bool) {
	for i := len(s.Execs) - 1; i >= 0; i-- {
		block := &s.Execs[i]
		if block.ID != id {
			continue
		}
		command, ok := strings.CutSuffix(block.Text, "\n· running")
		if !ok {
			return
		}
		status := "completed"
		if isError {
			status = "failed"
		}
		block.Text = command + "\n· " + status + "\n" + Sanitize(output)
		return
	}
}
func (s *ClientState) AttachLiveExecs() {
	p := s.pager()
	if !p.FollowLatest || !p.AtLastPage() || p.Index == nil {
		return
	}
	page := &ExecPage{Session: copyStringPointer(p.Session), Index: int(*p.Index)}
	submission := s.Submissions
	for i := range s.PendingExecOrigins {
		if s.PendingExecOrigins[i].origin.page == nil && s.PendingExecOrigins[i].origin.submission == submission {
			s.PendingExecOrigins[i].origin.page = page
		}
	}
	for i := range s.Execs {
		if s.Execs[i].Page == nil && s.Execs[i].Submission == submission {
			s.Execs[i].Page = &ExecPage{Session: copyStringPointer(page.Session), Index: page.Index}
		}
	}
}

// InsertExecs places shell blocks at the conversation position they started in.
func InsertExecs(blocks *[]Block, execs []ExecBlock, seen map[string]int) {
	floor := 0
	for _, exec := range execs {
		section := Section{Kind: KindExec, Text: exec.Text, Images: nil}
		at := exec.After
		for i := len(*blocks) - 1; i >= 0; i-- {
			if (*blocks)[i].Content == exec.Anchor {
				at = i + 1
				break
			}
		}
		at = max(at, floor)
		at = min(at, len(*blocks))
		base := "exec:" + truncateRunes(exec.ID, 128)
		block := Block{Content: ContentHash(section), Section: section, ID: UniqueID(base, seen)}
		*blocks = append(*blocks, Block{})
		copy((*blocks)[at+1:], (*blocks)[at:])
		(*blocks)[at] = block
		floor = at + 1
	}
}
func truncateRunes(text string, maxRunes int) string {
	if len([]rune(text)) <= maxRunes {
		return text
	}
	return string([]rune(text)[:maxRunes])
}
