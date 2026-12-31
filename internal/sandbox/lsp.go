package sandbox

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"io/fs"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strconv"
	"strings"
	"sync"
	"syscall"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/cleanup"
)

const (
	lspMaxOutputBytes       = 48_000
	lspMaxPayloadBytes      = 32_000
	lspMaxLocations         = 200
	lspMaxDocumentSymbols   = 200
	lspMaxSymbolDepth       = 16
	lspMaxWorkspaceSymbols  = 200
	lspMaxSignatures        = 16
	lspMaxSignatureParams   = 64
	lspMaxHoverParts        = 64
	lspMaxDiagnostics       = 200
	lspMaxFormatEdits       = 256
	lspMaxRenameFiles       = 32
	lspMaxRenameEdits       = 256
	lspMaxEditTextBytes     = 1_048_576
	lspMaxDisplayBytes      = 4096
	lspMaxURIBytes          = 4096
	lspMaxQueryBytes        = 256
	lspMaxNewNameBytes      = 256
	lspIdleTimeout          = 30 * time.Second
	lspStderrExcerptLimit   = 16_385
	lspResponseBudget       = 4 * 1_048_576
	lspRequestTimeout       = 3 * time.Second
	lspHeaderLimit          = 1024
	lspMessageLimit         = 512
	lspFrameLimit           = 1_048_576
	lspShutdownTimeout      = 250 * time.Millisecond
	lspStderrCleanupTimeout = 200 * time.Millisecond
)

var errLSPTimeout = errors.New("LSP request timed out")

func lspDenied(message string) error { return denied(message) }

func lspURI(path string) (string, error) {
	var builder strings.Builder
	builder.WriteString("file://")
	for _, b := range []byte(path) {
		if b >= 'a' && b <= 'z' || b >= 'A' && b <= 'Z' || b >= '0' && b <= '9' || strings.ContainsRune("/-._~", rune(b)) {
			builder.WriteByte(b)
		} else {
			fmt.Fprintf(&builder, "%%%02X", b)
		}
	}
	return builder.String(), nil
}

func lspHexDigit(b byte) (byte, bool) {
	switch {
	case b >= '0' && b <= '9':
		return b - '0', true
	case b >= 'a' && b <= 'f':
		return b - 'a' + 10, true
	case b >= 'A' && b <= 'F':
		return b - 'A' + 10, true
	}
	return 0, false
}

func lspPercentDecode(encoded string) ([]byte, error) {
	bytes := []byte(encoded)
	decoded := make([]byte, 0, len(bytes))
	for index := 0; index < len(bytes); {
		if bytes[index] != '%' {
			decoded = append(decoded, bytes[index])
			index++
			continue
		}
		if index+2 >= len(bytes) {
			return nil, lspDenied("rename edit URI has invalid percent encoding")
		}
		high, highOK := lspHexDigit(bytes[index+1])
		low, lowOK := lspHexDigit(bytes[index+2])
		if !highOK || !lowOK {
			return nil, lspDenied("rename edit URI has invalid percent encoding")
		}
		decoded = append(decoded, high<<4|low)
		index += 3
	}
	return decoded, nil
}

func lspFileURIPath(value string) (string, error) {
	if len(value) > lspMaxURIBytes || hasControl(value) {
		return "", lspDenied("rename edit URI is invalid or too long")
	}
	rest, ok := strings.CutPrefix(value, "file://")
	if !ok {
		return "", lspDenied("rename edit URI must use file://")
	}
	var encoded string
	if local, localOK := strings.CutPrefix(rest, "localhost"); localOK {
		if !strings.HasPrefix(local, "/") {
			return "", lspDenied("rename edit URI has an invalid authority")
		}
		encoded = local
	} else if strings.HasPrefix(rest, "/") {
		encoded = rest
	} else {
		return "", lspDenied("rename edit URI has an invalid authority")
	}
	if strings.ContainsAny(encoded, "?#") {
		return "", lspDenied("rename edit URI must not contain a query or fragment")
	}
	decoded, err := lspPercentDecode(encoded)
	if err != nil {
		return "", err
	}
	for _, b := range decoded {
		if b == 0 || b < 0x20 || b == 0x7f {
			return "", lspDenied("rename edit URI contains control characters")
		}
	}
	if !utf8.Valid(decoded) {
		return "", lspDenied("rename edit URI is not valid UTF-8")
	}
	path := string(decoded)
	if !filepath.IsAbs(path) {
		return "", lspDenied("rename edit URI must be absolute")
	}
	return path, nil
}

func lspWorkspaceRelative(workspace, uri string) (string, error) {
	path, err := lspFileURIPath(uri)
	if err != nil {
		return "", err
	}
	relative, ok := stripPrefix(path, workspace)
	if !ok {
		return "", lspDenied("rename edit is outside the workspace")
	}
	if relative == "" {
		return "", lspDenied("rename edit must name a file inside the workspace")
	}
	current := workspace
	for _, part := range strings.Split(relative, "/") {
		if part == "" || part == "." {
			continue
		}
		if part == ".." {
			return "", lspDenied("rename edit contains path traversal")
		}
		current = join(current, part)
		info, statErr := os.Lstat(current)
		switch {
		case statErr == nil && info.Mode()&fs.ModeSymlink != 0:
			return "", lspDenied("rename edit traverses a symlink")
		case statErr == nil:
		case errors.Is(statErr, fs.ErrNotExist):
			goto checked
		default:
			return "", statErr
		}
	}
checked:
	info, statErr := os.Lstat(path)
	switch {
	case statErr == nil && !info.Mode().IsRegular():
		return "", lspDenied("rename edit must target a regular file")
	case statErr == nil:
	case errors.Is(statErr, fs.ErrNotExist):
		parent := filepath.Dir(path)
		canonicalParent, canonicalErr := canonical(parent)
		if canonicalErr != nil || !within(canonicalParent, workspace) {
			return "", lspDenied("rename edit parent is outside the workspace")
		}
	default:
		return "", statErr
	}
	if resolved, resolveErr := canonical(path); resolveErr == nil && !within(resolved, workspace) {
		return "", lspDenied("rename edit resolves outside the workspace")
	}
	parts := []string{}
	for _, part := range strings.Split(relative, "/") {
		if part == "" || part == "." {
			continue
		}
		if part == ".." {
			return "", lspDenied("rename edit contains path traversal")
		}
		if !utf8.ValidString(part) {
			return "", lspDenied("rename edit path must be UTF-8")
		}
		parts = append(parts, part)
	}
	return strings.Join(parts, "/"), nil
}

func lspSource(path string) (string, error) {
	file, err := os.OpenFile(path, os.O_RDONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0)
	if err != nil {
		return "", ioFailure(err)
	}
	defer cleanup.Close(file)
	info, err := file.Stat()
	if err != nil {
		return "", ioFailure(err)
	}
	if !info.Mode().IsRegular() {
		return "", failed("LSP requires a regular source file")
	}
	data, err := io.ReadAll(io.LimitReader(file, 1_048_577))
	if err != nil {
		return "", ioFailure(err)
	}
	if len(data) > 1_048_576 {
		return "", failed("LSP source exceeds 1 MiB")
	}
	if !utf8.Valid(data) {
		return "", failed("LSP source is not valid UTF-8")
	}
	return string(data), nil
}

type lspWire struct {
	output    *bufio.Reader
	remaining int
	messages  int
}

func (w *lspWire) reset() {
	w.remaining = lspResponseBudget
	w.messages = 0
}

func lspSend(ctx context.Context, input io.Writer, value any) error {
	bytes, err := json.Marshal(value, json.Deterministic(true))
	if err != nil {
		return failed(err.Error())
	}
	frame := append([]byte(fmt.Sprintf("Content-Length: %d\r\n\r\n", len(bytes))), bytes...)
	done := make(chan error, 1)
	go func() {
		_, writeErr := input.Write(frame)
		done <- writeErr
	}()
	select {
	case writeErr := <-done:
		if writeErr != nil {
			return ioFailure(writeErr)
		}
		return nil
	case <-ctx.Done():
		return ctx.Err()
	}
}

func (w *lspWire) receive() (map[string]jsontext.Value, error) {
	w.messages++
	if w.messages > lspMessageLimit {
		return nil, failed("LSP notification limit exceeded")
	}
	header := make([]byte, 0, 128)
	for !bytes.HasSuffix(header, []byte("\r\n\r\n")) {
		if len(header) >= lspHeaderLimit {
			return nil, failed("LSP header exceeds 1024 bytes")
		}
		b, err := w.output.ReadByte()
		if err != nil {
			return nil, err
		}
		header = append(header, b)
	}
	if !utf8.Valid(header) {
		return nil, failed("invalid UTF-8 in LSP header")
	}
	var length *int
	for _, line := range strings.Split(string(header), "\r\n") {
		if line == "" {
			continue
		}
		name, value, ok := strings.Cut(line, ":")
		if !ok {
			return nil, failed("invalid LSP header")
		}
		if strings.EqualFold(name, "Content-Length") {
			if length != nil {
				return nil, failed("duplicate LSP Content-Length")
			}
			trimmed := strings.TrimSpace(value)
			if trimmed == "" || strings.HasPrefix(trimmed, "-") {
				return nil, failed("invalid LSP Content-Length")
			}
			unsigned, parseErr := strconv.ParseUint(trimmed, 10, 32)
			if parseErr != nil {
				return nil, failed("invalid LSP Content-Length")
			}
			if unsigned > lspFrameLimit {
				return nil, failed("LSP response budget exceeded")
			}
			value := int(unsigned)
			length = &value
		}
	}
	if length == nil {
		return nil, failed("missing LSP Content-Length")
	}
	if *length > lspFrameLimit || *length > w.remaining {
		return nil, failed("LSP response budget exceeded")
	}
	w.remaining -= *length
	data := make([]byte, *length)
	if _, err := io.ReadFull(w.output, data); err != nil {
		return nil, err
	}
	message, ok := rawObject(data)
	if !ok {
		return nil, failed("invalid LSP JSON or non-object message")
	}
	if version, ok := rawString(message["jsonrpc"]); !ok || version != "2.0" {
		return nil, failed("invalid LSP protocol version")
	}
	return message, nil
}

func lspReceive(ctx context.Context, wire *lspWire) (map[string]jsontext.Value, error) {
	type result struct {
		message map[string]jsontext.Value
		err     error
	}
	done := make(chan result, 1)
	go func() {
		message, err := wire.receive()
		done <- result{message, err}
	}()
	select {
	case received := <-done:
		return received.message, received.err
	case <-ctx.Done():
		return nil, ctx.Err()
	}
}

func lspRejectServerRequest(ctx context.Context, input io.Writer, message map[string]jsontext.Value, text string) error {
	return lspSend(ctx, input, map[string]any{
		"jsonrpc": "2.0",
		"id":      message["id"],
		"error":   map[string]any{"code": -32601, "message": text},
	})
}

func (w *lspWire) publishedDiagnostics(ctx context.Context, input io.Writer, document string, version uint64) (jsontext.Value, error) {
	for {
		message, err := lspReceive(ctx, w)
		if err != nil {
			return nil, err
		}
		if method, ok := rawString(message["method"]); ok && method == "textDocument/publishDiagnostics" {
			params, _ := rawObject(message["params"])
			uri, _ := rawString(params["uri"])
			published, hasVersion := rawInt64(params["version"])
			if uri == document && (!hasVersion || published == int64(version)) {
				if diagnostics, ok := params["diagnostics"]; ok {
					return rawClone(diagnostics), nil
				}
				return jsontext.Value("null"), nil
			}
		}
		if _, present := message["id"]; present {
			if err := lspRejectServerRequest(ctx, input, message, "client operation is not supported"); err != nil {
				return nil, err
			}
		}
	}
}

func (w *lspWire) response(ctx context.Context, input io.Writer, id uint64) (jsontext.Value, error) {
	for {
		message, err := lspReceive(ctx, w)
		if err != nil {
			return nil, err
		}
		if _, present := message["method"]; present {
			if _, hasID := message["id"]; hasID {
				if err := lspRejectServerRequest(ctx, input, message, "client operation is not supported"); err != nil {
					return nil, err
				}
			}
			continue
		}
		responseID, ok := rawUint64(message["id"])
		if !ok || responseID != id {
			return nil, failed("unexpected LSP response ID")
		}
		if errorValue, present := message["error"]; present {
			return nil, failed("language server rejected request: " + string(errorValue))
		}
		result, present := message["result"]
		if !present {
			return nil, failed("LSP response lacks a result")
		}
		return rawClone(result), nil
	}
}

type lspPoolKey struct {
	workspace string
	program   string
	arguments string
}

type lspPool struct {
	mu       sync.Mutex
	sessions map[lspPoolKey]*lspServer
	warnings map[lspPoolKey]string
}

func newLSPPool() *lspPool {
	return &lspPool{sessions: map[lspPoolKey]*lspServer{}, warnings: map[lspPoolKey]string{}}
}

func (p *lspPool) close() {
	p.mu.Lock()
	sessions := make([]*lspServer, 0, len(p.sessions))
	for _, server := range p.sessions {
		sessions = append(sessions, server)
	}
	p.sessions = map[lspPoolKey]*lspServer{}
	p.warnings = map[lspPoolKey]string{}
	p.mu.Unlock()
	for _, server := range sessions {
		server.close()
	}
}

func (p *lspPool) scheduleIdle(server *lspServer, key lspPoolKey) {
	if server.idleTimer != nil {
		server.idleTimer.Stop()
	}
	server.generation++
	generation := server.generation
	server.idleTimer = time.AfterFunc(lspIdleTimeout, func() {
		p.mu.Lock()
		current, present := p.sessions[key]
		expired := present && current == server && current.generation == generation
		if expired {
			delete(p.sessions, key)
		}
		p.mu.Unlock()
		if expired {
			server.close()
		}
	})
}

type lspOpenDocument struct {
	version  int64
	language string
}

type lspServer struct {
	cmd          *exec.Cmd
	group        *cgroup
	pid          int
	stdin        *os.File
	stdout       *os.File
	stderr       *os.File
	reader       *bufio.Reader
	wire         *lspWire
	stderrMu     sync.Mutex
	stderrBuffer []byte
	stderrDone   chan struct{}
	waitDone     chan struct{}
	waitErr      error
	home         string
	capabilities jsontext.Value
	documents    map[string]lspOpenDocument
	nextID       uint64
	lastUsed     time.Time
	generation   uint64
	idleTimer    *time.Timer
	stopped      bool
}

func lspEncodeArguments(arguments []string) string {
	return strconv.Itoa(len(arguments)) + "\x00" + strings.Join(arguments, "\x00")
}

func lspDecodeArguments(encoded string) []string {
	parts := strings.Split(encoded, "\x00")
	if len(parts) == 0 {
		return nil
	}
	count, err := strconv.Atoi(parts[0])
	if err != nil || count < 0 || count != len(parts)-1 {
		return nil
	}
	return slices.Clone(parts[1:])
}

func lspSpawn(profile *Profile, key lspPoolKey) (*lspServer, error) {
	home, err := privateDirectory(profile.Scratch, "spore-lsp-")
	if err != nil {
		return nil, ioFailure(err)
	}
	fail := func(err error) (*lspServer, error) {
		cleanup.RemoveAll(home)
		return nil, err
	}
	stdinRead, stdinWrite, err := os.Pipe()
	if err != nil {
		return fail(ioFailure(err))
	}
	stdoutRead, stdoutWrite, err := os.Pipe()
	if err != nil {
		cleanup.Close(stdinRead)
		cleanup.Close(stdinWrite)
		return fail(ioFailure(err))
	}
	stderrRead, stderrWrite, err := os.Pipe()
	if err != nil {
		cleanup.Close(stdinRead)
		cleanup.Close(stdinWrite)
		cleanup.Close(stdoutRead)
		cleanup.Close(stdoutWrite)
		return fail(ioFailure(err))
	}
	arguments := lspDecodeArguments(key.arguments)
	command := exec.Command(key.program, arguments...)
	command.Dir = profile.Workspace
	command.Env = []string{"PATH=/usr/bin:/bin", "HOME=" + home, "TMPDIR=" + home}
	command.Stdin = stdinRead
	command.Stdout = stdoutWrite
	command.Stderr = stderrWrite
	group, err := start(command, profile.Limits)
	cleanup.Close(stdinRead)
	cleanup.Close(stdoutWrite)
	cleanup.Close(stderrWrite)
	if err != nil {
		cleanup.Close(stdinWrite)
		cleanup.Close(stdoutRead)
		cleanup.Close(stderrRead)
		return fail(err)
	}
	server := &lspServer{
		cmd:          command,
		group:        group,
		pid:          command.Process.Pid,
		stdin:        stdinWrite,
		stdout:       stdoutRead,
		stderr:       stderrRead,
		reader:       bufio.NewReader(stdoutRead),
		wire:         &lspWire{remaining: lspResponseBudget},
		stderrDone:   make(chan struct{}),
		waitDone:     make(chan struct{}),
		home:         home,
		capabilities: jsontext.Value("null"),
		documents:    map[string]lspOpenDocument{},
		nextID:       2,
		lastUsed:     time.Now(),
	}
	server.wire.output = server.reader
	go func() {
		server.waitErr = command.Wait()
		close(server.waitDone)
	}()
	go func() {
		defer close(server.stderrDone)
		chunk := make([]byte, 8192)
		for {
			read, readErr := stderrRead.Read(chunk)
			if read > 0 {
				server.stderrMu.Lock()
				room := lspStderrExcerptLimit - len(server.stderrBuffer)
				if room > 0 {
					server.stderrBuffer = append(server.stderrBuffer, chunk[:min(read, room)]...)
				}
				server.stderrMu.Unlock()
			}
			if readErr != nil {
				return
			}
		}
	}()
	return server, nil
}

func (s *lspServer) exited() bool {
	select {
	case <-s.waitDone:
		return true
	default:
		return false
	}
}

func (s *lspServer) initialize(ctx context.Context, root string) error {
	if err := lspSend(ctx, s.stdin, map[string]any{
		"jsonrpc": "2.0", "id": 1, "method": "initialize",
		"params": map[string]any{
			"processId": nil,
			"rootUri":   root,
			"capabilities": map[string]any{
				"general": map[string]any{"positionEncodings": []string{"utf-16"}},
				"workspace": map[string]any{
					"workspaceEdit": map[string]any{"documentChanges": true},
				},
				"textDocument": map[string]any{
					"diagnostic":     map[string]any{},
					"documentSymbol": map[string]any{"hierarchicalDocumentSymbolSupport": true},
					"signatureHelp": map[string]any{
						"signatureInformation": map[string]any{"documentationFormat": []string{"markdown", "plaintext"}},
					},
				},
			},
			"workspaceFolders": []any{map[string]any{"uri": root, "name": "workspace"}},
		},
	}); err != nil {
		return err
	}
	initialized, err := s.wire.response(ctx, s.stdin, 1)
	if err != nil {
		return err
	}
	response, _ := rawObject(initialized)
	capabilities, _ := response["capabilities"]
	if capabilityObject, ok := rawObject(capabilities); ok {
		if encoding, ok := rawString(capabilityObject["positionEncoding"]); ok && encoding != "utf-16" {
			return failed("server selected unsupported position encoding")
		}
	}
	if capabilities != nil {
		s.capabilities = rawClone(capabilities)
	}
	return lspSend(ctx, s.stdin, map[string]any{"jsonrpc": "2.0", "method": "initialized", "params": map[string]any{}})
}

func lspMethod(action string) string {
	switch action {
	case "definition":
		return "textDocument/definition"
	case "references":
		return "textDocument/references"
	case "hover":
		return "textDocument/hover"
	case "document_symbols":
		return "textDocument/documentSymbol"
	case "diagnostics":
		return "textDocument/diagnostic"
	case "implementation":
		return "textDocument/implementation"
	case "type_definition":
		return "textDocument/typeDefinition"
	case "signature_help":
		return "textDocument/signatureHelp"
	case "workspace_symbols":
		return "workspace/symbol"
	case "formatting":
		return "textDocument/formatting"
	case "rename":
		return "textDocument/rename"
	}
	return ""
}

func lspUsesPosition(action string) bool {
	switch action {
	case "definition", "references", "hover", "implementation", "type_definition", "signature_help", "rename":
		return true
	}
	return false
}

func lspRequestParams(action, document string, line, character uint32, query, newName string) map[string]any {
	if lspUsesPosition(action) {
		params := map[string]any{
			"textDocument": map[string]any{"uri": document},
			"position":     map[string]any{"line": line, "character": character},
		}
		if action == "references" {
			params["context"] = map[string]any{"includeDeclaration": true}
		}
		if action == "rename" {
			params["newName"] = newName
		}
		return params
	}
	switch action {
	case "workspace_symbols":
		return map[string]any{"query": query}
	case "formatting":
		return map[string]any{
			"textDocument": map[string]any{"uri": document},
			"options":      map[string]any{"tabSize": 4, "insertSpaces": true},
		}
	default:
		return map[string]any{"textDocument": map[string]any{"uri": document}}
	}
}

func (s *lspServer) request(ctx context.Context, action, document, language, text string, line, character uint32, query, newName string) (jsontext.Value, error) {
	s.wire.reset()
	var version int64
	if open, present := s.documents[document]; present && open.language == language {
		version = open.version + 1
		if err := lspSend(ctx, s.stdin, map[string]any{
			"jsonrpc": "2.0", "method": "textDocument/didChange",
			"params": map[string]any{
				"textDocument":   map[string]any{"uri": document, "version": version},
				"contentChanges": []any{map[string]any{"text": text}},
			},
		}); err != nil {
			return nil, err
		}
		open.version = version
		s.documents[document] = open
	} else {
		if present {
			if err := lspSend(ctx, s.stdin, map[string]any{
				"jsonrpc": "2.0", "method": "textDocument/didClose",
				"params": map[string]any{"textDocument": map[string]any{"uri": document}},
			}); err != nil {
				return nil, err
			}
		}
		if err := lspSend(ctx, s.stdin, map[string]any{
			"jsonrpc": "2.0", "method": "textDocument/didOpen",
			"params": map[string]any{"textDocument": map[string]any{
				"uri": document, "languageId": language, "version": 1, "text": text,
			}},
		}); err != nil {
			return nil, err
		}
		s.documents[document] = lspOpenDocument{version: 1, language: language}
		version = 1
	}
	capabilities, _ := rawObject(s.capabilities)
	_, hasDiagnosticProvider := capabilities["diagnosticProvider"]
	pushed := action == "diagnostics" && !hasDiagnosticProvider
	if pushed {
		return s.wire.publishedDiagnostics(ctx, s.stdin, document, uint64(version))
	}
	id := s.nextID
	s.nextID++
	if err := lspSend(ctx, s.stdin, map[string]any{
		"jsonrpc": "2.0", "id": id, "method": lspMethod(action),
		"params": lspRequestParams(action, document, line, character, query, newName),
	}); err != nil {
		return nil, err
	}
	return s.wire.response(ctx, s.stdin, id)
}

func (s *lspServer) stderrLength() int {
	s.stderrMu.Lock()
	defer s.stderrMu.Unlock()
	return len(s.stderrBuffer)
}

func (s *lspServer) takeStderr() string {
	time.Sleep(time.Millisecond)
	previous := s.stderrLength()
	for previous < lspStderrExcerptLimit {
		time.Sleep(time.Millisecond)
		current := s.stderrLength()
		if current == previous {
			break
		}
		previous = current
	}
	s.stderrMu.Lock()
	defer s.stderrMu.Unlock()
	text := lossyUTF8(s.stderrBuffer)
	s.stderrBuffer = nil
	return text
}

func (s *lspServer) cleanup() {
	if s.idleTimer != nil {
		s.idleTimer.Stop()
		s.idleTimer = nil
	}
	cleanup.Report(syscall.Kill(-s.pid, syscall.SIGKILL))
	cleanup.Close(s.stdin)
	cleanup.Close(s.stdout)
	cleanup.Close(s.stderr)
	if s.group != nil {
		s.group.close()
		s.group = nil
	}
	if s.home != "" {
		cleanup.RemoveAll(s.home)
		s.home = ""
	}
}

func (s *lspServer) stopAndExcerpt() (string, bool) {
	if s.stopped {
		return "", true
	}
	s.stopped = true
	if s.idleTimer != nil {
		s.idleTimer.Stop()
		s.idleTimer = nil
	}
	if s.cmd.Process != nil {
		_ = s.cmd.Process.Kill()
	}
	<-s.waitDone
	closed := true
	select {
	case <-s.stderrDone:
	case <-time.After(lspStderrCleanupTimeout):
		closed = false
	}
	s.stderrMu.Lock()
	excerpt := lossyUTF8(s.stderrBuffer)
	s.stderrMu.Unlock()
	if !closed {
		if excerpt != "" {
			excerpt += "\n"
		}
		excerpt += "stderr did not close after process cleanup"
	}
	s.cleanup()
	return excerpt, closed
}

func (s *lspServer) close() {
	if s.idleTimer != nil {
		s.idleTimer.Stop()
		s.idleTimer = nil
	}
	if !s.stopped && !s.exited() {
		s.wire.reset()
		id := s.nextID
		s.nextID++
		ctx, cancel := context.WithTimeout(context.Background(), lspShutdownTimeout)
		_ = lspSend(ctx, s.stdin, map[string]any{"jsonrpc": "2.0", "id": id, "method": "shutdown", "params": nil})
		_, _ = s.wire.response(ctx, s.stdin, id)
		_ = lspSend(ctx, s.stdin, map[string]any{"jsonrpc": "2.0", "method": "exit"})
		cancel()
	}
	s.stopAndExcerpt()
}

func lspRestartWarning(stderr string) string {
	warning := "warning: language server restarted after exiting unexpectedly"
	if trimmed := strings.TrimSpace(stderr); trimmed != "" {
		warning += ": " + lspSafeText(trimmed, 1024)
	}
	return warning
}

func lspAppendStderr(stderr, warning string) string {
	if stderr != "" {
		stderr += "\n"
	}
	return stderr + warning
}

func lspSafeText(text string, limit int) string {
	var output strings.Builder
	truncated := false
	for _, character := range text {
		if unicode.IsControl(character) && character != '\n' && character != '\t' {
			character = ' '
		}
		size := utf8.RuneLen(character)
		if output.Len()+size > limit {
			truncated = true
			break
		}
		output.WriteRune(character)
	}
	if truncated {
		output.WriteRune('…')
	}
	return output.String()
}

func lspObject(value jsontext.Value, what string) (map[string]jsontext.Value, error) {
	object, ok := rawObject(value)
	if !ok {
		return nil, failed("invalid LSP " + what + " payload")
	}
	return object, nil
}

func lspString(value jsontext.Value, what string) (string, error) {
	text, ok := rawString(value)
	if !ok {
		return "", failed("invalid LSP " + what + " payload")
	}
	return text, nil
}

func lspPosition(value jsontext.Value, what string) (map[string]any, error) {
	position, err := lspObject(value, what)
	if err != nil {
		return nil, err
	}
	line, lineOK := rawUint64(position["line"])
	if !lineOK || line > 0xffffffff {
		return nil, failed("invalid LSP " + what + " line")
	}
	character, characterOK := rawUint64(position["character"])
	if !characterOK || character > 0xffffffff {
		return nil, failed("invalid LSP " + what + " character")
	}
	return map[string]any{"line": line, "character": character}, nil
}

func lspRange(value jsontext.Value, what string) (map[string]any, error) {
	r, err := lspObject(value, what)
	if err != nil {
		return nil, err
	}
	startRaw, present := r["start"]
	if !present {
		return nil, failed("invalid LSP " + what + " start")
	}
	endRaw, present := r["end"]
	if !present {
		return nil, failed("invalid LSP " + what + " end")
	}
	start, err := lspPosition(startRaw, what)
	if err != nil {
		return nil, err
	}
	end, err := lspPosition(endRaw, what)
	if err != nil {
		return nil, err
	}
	return map[string]any{"start": start, "end": end}, nil
}

func lspURIValue(value jsontext.Value, what string) (string, error) {
	uri, err := lspString(value, what)
	if err != nil {
		return "", err
	}
	if len(uri) > lspMaxURIBytes || hasControl(uri) {
		return "", failed("invalid or oversized LSP " + what + " URI")
	}
	return uri, nil
}

func lspLocation(value jsontext.Value) (map[string]any, error) {
	location, err := lspObject(value, "location")
	if err != nil {
		return nil, err
	}
	if target, present := location["targetUri"]; present {
		uri, err := lspURIValue(target, "target location")
		if err != nil {
			return nil, err
		}
		targetRangeRaw, present := location["targetRange"]
		if !present {
			return nil, failed("invalid LSP target location range")
		}
		targetRange, err := lspRange(targetRangeRaw, "target location")
		if err != nil {
			return nil, err
		}
		targetSelectionRaw, present := location["targetSelectionRange"]
		if !present {
			return nil, failed("invalid LSP target selection range")
		}
		targetSelection, err := lspRange(targetSelectionRaw, "target selection")
		if err != nil {
			return nil, err
		}
		normalized := map[string]any{
			"targetUri": uri, "targetRange": targetRange, "targetSelectionRange": targetSelection,
		}
		if origin, present := location["originSelectionRange"]; present {
			value, err := lspRange(origin, "origin selection")
			if err != nil {
				return nil, err
			}
			normalized["originSelectionRange"] = value
		}
		return normalized, nil
	}
	uriRaw, present := location["uri"]
	if !present {
		return nil, failed("invalid LSP location URI")
	}
	uri, err := lspURIValue(uriRaw, "location")
	if err != nil {
		return nil, err
	}
	rangeRaw, present := location["range"]
	if !present {
		return nil, failed("invalid LSP location range")
	}
	rangeValue, err := lspRange(rangeRaw, "location")
	if err != nil {
		return nil, err
	}
	return map[string]any{"uri": uri, "range": rangeValue}, nil
}

func lspLocations(value jsontext.Value) (any, error) {
	if value.Kind() == 'n' {
		return nil, nil
	}
	items, isArray := rawArray(value)
	if !isArray {
		items = []jsontext.Value{value}
	}
	if len(items) > lspMaxLocations {
		return nil, failed("LSP returned more than %d locations; narrow the request", lspMaxLocations)
	}
	locations := make([]any, 0, len(items))
	for _, item := range items {
		location, err := lspLocation(item)
		if err != nil {
			return nil, err
		}
		locations = append(locations, location)
	}
	return locations, nil
}

func lspMarkup(value jsontext.Value, what string) (any, error) {
	if text, ok := rawString(value); ok {
		return lspSafeText(text, lspMaxDisplayBytes), nil
	}
	markup, err := lspObject(value, what)
	if err != nil {
		return nil, err
	}
	kindRaw, present := markup["kind"]
	if !present {
		return nil, failed("invalid LSP " + what + " kind")
	}
	kind, err := lspString(kindRaw, what)
	if err != nil {
		return nil, err
	}
	if kind != "markdown" && kind != "plaintext" {
		return nil, failed("unsupported LSP " + what + " kind")
	}
	valueRaw, present := markup["value"]
	if !present {
		return nil, failed("invalid LSP " + what + " value")
	}
	text, err := lspString(valueRaw, what)
	if err != nil {
		return nil, err
	}
	return map[string]any{"kind": kind, "value": lspSafeText(text, lspMaxDisplayBytes)}, nil
}

func lspHover(value jsontext.Value) (any, error) {
	if value.Kind() == 'n' {
		return nil, nil
	}
	hover, err := lspObject(value, "hover")
	if err != nil {
		return nil, err
	}
	contentsRaw, present := hover["contents"]
	if !present {
		return nil, failed("invalid LSP hover contents")
	}
	var contents any
	if text, ok := rawString(contentsRaw); ok {
		contents = lspSafeText(text, lspMaxDisplayBytes)
	} else if parts, ok := rawArray(contentsRaw); ok {
		if len(parts) > lspMaxHoverParts {
			return nil, failed("LSP hover has too many parts")
		}
		normalized := make([]any, 0, len(parts))
		for _, part := range parts {
			if marked, ok := rawObject(part); ok {
				if languageRaw, present := marked["language"]; present {
					languageText, err := lspString(languageRaw, "hover language")
					if err != nil {
						return nil, err
					}
					valueRaw, present := marked["value"]
					if !present {
						return nil, failed("invalid LSP hover value")
					}
					valueText, err := lspString(valueRaw, "hover")
					if err != nil {
						return nil, err
					}
					normalized = append(normalized, map[string]any{
						"language": lspSafeText(languageText, 64),
						"value":    lspSafeText(valueText, lspMaxDisplayBytes),
					})
					continue
				}
			}
			item, err := lspMarkup(part, "hover")
			if err != nil {
				return nil, err
			}
			normalized = append(normalized, item)
		}
		contents = normalized
	} else if marked, ok := rawObject(contentsRaw); ok {
		if languageRaw, present := marked["language"]; present {
			languageText, err := lspString(languageRaw, "hover language")
			if err != nil {
				return nil, err
			}
			valueRaw, present := marked["value"]
			if !present {
				return nil, failed("invalid LSP hover value")
			}
			valueText, err := lspString(valueRaw, "hover")
			if err != nil {
				return nil, err
			}
			contents = map[string]any{
				"language": lspSafeText(languageText, 64),
				"value":    lspSafeText(valueText, lspMaxDisplayBytes),
			}
		}
	}
	if contents == nil {
		markup, err := lspMarkup(contentsRaw, "hover")
		if err != nil {
			return nil, err
		}
		contents = markup
	}
	normalized := map[string]any{"contents": contents}
	if rangeRaw, present := hover["range"]; present {
		rangeValue, err := lspRange(rangeRaw, "hover")
		if err != nil {
			return nil, err
		}
		normalized["range"] = rangeValue
	}
	return normalized, nil
}

func lspSymbolKind(value jsontext.Value, what string) (uint64, error) {
	kind, ok := rawUint64(value)
	if !ok || kind < 1 || kind > 26 {
		return 0, failed("invalid LSP " + what + " kind")
	}
	return kind, nil
}

func lspDocumentSymbol(value jsontext.Value, depth int, count *int) (any, error) {
	*count++
	if *count > lspMaxDocumentSymbols {
		return nil, failed("LSP returned more than %d document symbols", lspMaxDocumentSymbols)
	}
	symbol, err := lspObject(value, "document symbol")
	if err != nil {
		return nil, err
	}
	nameRaw, present := symbol["name"]
	if !present {
		return nil, failed("invalid LSP document symbol name")
	}
	name, err := lspString(nameRaw, "document symbol")
	if err != nil {
		return nil, err
	}
	kindRaw, present := symbol["kind"]
	if !present {
		return nil, failed("invalid LSP document symbol kind")
	}
	kind, err := lspSymbolKind(kindRaw, "document symbol")
	if err != nil {
		return nil, err
	}
	normalized := map[string]any{"name": lspSafeText(name, lspMaxDisplayBytes), "kind": kind}
	if detailRaw, present := symbol["detail"]; present {
		detail, err := lspString(detailRaw, "document symbol detail")
		if err != nil {
			return nil, err
		}
		normalized["detail"] = lspSafeText(detail, lspMaxDisplayBytes)
	}
	if locationRaw, present := symbol["location"]; present {
		location, err := lspLocation(locationRaw)
		if err != nil {
			return nil, err
		}
		normalized["location"] = location
		if containerRaw, present := symbol["containerName"]; present {
			container, err := lspString(containerRaw, "document symbol container")
			if err != nil {
				return nil, err
			}
			normalized["containerName"] = lspSafeText(container, lspMaxDisplayBytes)
		}
		return normalized, nil
	}
	rangeRaw, present := symbol["range"]
	if !present {
		return nil, failed("invalid LSP document symbol range")
	}
	rangeValue, err := lspRange(rangeRaw, "document symbol")
	if err != nil {
		return nil, err
	}
	normalized["range"] = rangeValue
	selectionRaw, present := symbol["selectionRange"]
	if !present {
		return nil, failed("invalid LSP document symbol selection range")
	}
	selection, err := lspRange(selectionRaw, "document symbol selection")
	if err != nil {
		return nil, err
	}
	normalized["selectionRange"] = selection
	if childrenRaw, present := symbol["children"]; present {
		if depth >= lspMaxSymbolDepth {
			return nil, failed("LSP document symbol nesting is too deep")
		}
		children, ok := rawArray(childrenRaw)
		if !ok {
			return nil, failed("invalid LSP document symbol children")
		}
		normalizedChildren := make([]any, 0, len(children))
		for _, child := range children {
			item, err := lspDocumentSymbol(child, depth+1, count)
			if err != nil {
				return nil, err
			}
			normalizedChildren = append(normalizedChildren, item)
		}
		normalized["children"] = normalizedChildren
	}
	return normalized, nil
}

func lspDocumentSymbols(value jsontext.Value) (any, error) {
	if value.Kind() == 'n' {
		return nil, nil
	}
	symbols, ok := rawArray(value)
	if !ok {
		return nil, failed("invalid LSP document symbols payload")
	}
	count := 0
	normalized := make([]any, 0, len(symbols))
	for _, symbol := range symbols {
		item, err := lspDocumentSymbol(symbol, 0, &count)
		if err != nil {
			return nil, err
		}
		normalized = append(normalized, item)
	}
	return normalized, nil
}

func lspWorkspaceSymbol(value jsontext.Value) (any, error) {
	symbol, err := lspObject(value, "workspace symbol")
	if err != nil {
		return nil, err
	}
	nameRaw, present := symbol["name"]
	if !present {
		return nil, failed("invalid LSP workspace symbol name")
	}
	name, err := lspString(nameRaw, "workspace symbol")
	if err != nil {
		return nil, err
	}
	kindRaw, present := symbol["kind"]
	if !present {
		return nil, failed("invalid LSP workspace symbol kind")
	}
	kind, err := lspSymbolKind(kindRaw, "workspace symbol")
	if err != nil {
		return nil, err
	}
	locationRaw, present := symbol["location"]
	if !present {
		return nil, failed("invalid LSP workspace symbol location")
	}
	locationObject, err := lspObject(locationRaw, "workspace symbol location")
	if err != nil {
		return nil, err
	}
	var location any
	if _, hasRange := locationObject["range"]; hasRange {
		location, err = lspLocation(locationRaw)
	} else {
		uriRaw, present := locationObject["uri"]
		if !present {
			return nil, failed("invalid LSP workspace symbol URI")
		}
		uri, uriErr := lspURIValue(uriRaw, "workspace symbol")
		if uriErr != nil {
			return nil, uriErr
		}
		location = map[string]any{"uri": uri}
	}
	if err != nil {
		return nil, err
	}
	normalized := map[string]any{"name": lspSafeText(name, lspMaxDisplayBytes), "kind": kind, "location": location}
	if containerRaw, present := symbol["containerName"]; present {
		container, err := lspString(containerRaw, "workspace symbol container")
		if err != nil {
			return nil, err
		}
		normalized["containerName"] = lspSafeText(container, lspMaxDisplayBytes)
	}
	return normalized, nil
}

func lspWorkspaceSymbols(value jsontext.Value) (any, bool, error) {
	if value.Kind() == 'n' {
		return []any{}, false, nil
	}
	symbols, ok := rawArray(value)
	if !ok {
		return nil, false, failed("invalid LSP workspace symbols payload")
	}
	truncated := len(symbols) > lspMaxWorkspaceSymbols
	if truncated {
		symbols = symbols[:lspMaxWorkspaceSymbols]
	}
	normalized := make([]any, 0, len(symbols))
	for _, symbol := range symbols {
		item, err := lspWorkspaceSymbol(symbol)
		if err != nil {
			return nil, false, err
		}
		normalized = append(normalized, item)
	}
	return normalized, truncated, nil
}

func lspSignatureLabel(value jsontext.Value) (any, error) {
	if label, ok := rawString(value); ok {
		text := lspSafeText(label, lspMaxDisplayBytes)
		if text == "" {
			return nil, failed("invalid empty LSP signature label")
		}
		return text, nil
	}
	offsets, ok := rawArray(value)
	if !ok || len(offsets) != 2 {
		return nil, failed("invalid LSP signature label")
	}
	start, startOK := rawUint64(offsets[0])
	end, endOK := rawUint64(offsets[1])
	if !startOK || !endOK || start > lspMaxDisplayBytes || end > lspMaxDisplayBytes || start > end {
		return nil, failed("invalid LSP signature label")
	}
	return []uint64{start, end}, nil
}

func lspDocumentation(value jsontext.Value) (any, error) {
	return lspMarkup(value, "documentation")
}

func lspSignature(value jsontext.Value) (any, error) {
	signature, err := lspObject(value, "signature")
	if err != nil {
		return nil, err
	}
	labelRaw, present := signature["label"]
	if !present {
		return nil, failed("invalid LSP signature label")
	}
	label, err := lspSignatureLabel(labelRaw)
	if err != nil {
		return nil, err
	}
	normalized := map[string]any{"label": label}
	if documentationRaw, present := signature["documentation"]; present {
		documentation, err := lspDocumentation(documentationRaw)
		if err != nil {
			return nil, err
		}
		normalized["documentation"] = documentation
	}
	if parametersRaw, present := signature["parameters"]; present {
		parameters, ok := rawArray(parametersRaw)
		if !ok {
			return nil, failed("invalid LSP signature parameters")
		}
		if len(parameters) > lspMaxSignatureParams {
			return nil, failed("LSP signature has more than %d parameters", lspMaxSignatureParams)
		}
		normalizedParameters := make([]any, 0, len(parameters))
		for _, parameterRaw := range parameters {
			parameter, err := lspObject(parameterRaw, "signature parameter")
			if err != nil {
				return nil, err
			}
			paramLabelRaw, present := parameter["label"]
			if !present {
				return nil, failed("invalid LSP parameter label")
			}
			paramLabel, err := lspSignatureLabel(paramLabelRaw)
			if err != nil {
				return nil, err
			}
			param := map[string]any{"label": paramLabel}
			if documentationRaw, present := parameter["documentation"]; present {
				documentation, err := lspDocumentation(documentationRaw)
				if err != nil {
					return nil, err
				}
				param["documentation"] = documentation
			}
			normalizedParameters = append(normalizedParameters, param)
		}
		normalized["parameters"] = normalizedParameters
	}
	return normalized, nil
}

func lspSignatureHelp(value jsontext.Value) (any, error) {
	if value.Kind() == 'n' {
		return nil, nil
	}
	help, err := lspObject(value, "signature help")
	if err != nil {
		return nil, err
	}
	signaturesRaw, present := help["signatures"]
	signaturesList, ok := rawArray(signaturesRaw)
	if !present || !ok {
		return nil, failed("invalid LSP signature help payload")
	}
	if len(signaturesList) > lspMaxSignatures {
		return nil, failed("LSP returned more than %d signatures", lspMaxSignatures)
	}
	signatures := make([]any, 0, len(signaturesList))
	for _, raw := range signaturesList {
		signature, err := lspSignature(raw)
		if err != nil {
			return nil, err
		}
		signatures = append(signatures, signature)
	}
	activeSignature := -1
	if activeRaw, present := help["activeSignature"]; present {
		if active, ok := rawUint64(activeRaw); ok {
			if active >= uint64(len(signatures)) {
				return nil, failed("LSP active signature is out of range")
			}
			activeSignature = int(active)
		}
	}
	normalized := map[string]any{"signatures": signatures}
	if activeSignature >= 0 {
		normalized["activeSignature"] = activeSignature
	}
	if activeRaw, present := help["activeParameter"]; present {
		if activeParameter, ok := rawUint64(activeRaw); ok {
			active := activeSignature
			if active < 0 {
				active = 0
			}
			parameters := 0
			if active >= 0 && active < len(signatures) {
				if signature, ok := signatures[active].(map[string]any); ok {
					if list, ok := signature["parameters"].([]any); ok {
						parameters = len(list)
					}
				}
			}
			if activeParameter >= uint64(parameters) {
				return nil, failed("LSP active parameter is out of range")
			}
			normalized["activeParameter"] = activeParameter
		}
	}
	return normalized, nil
}

func lspDiagnostic(value jsontext.Value) (map[string]jsontext.Value, error) {
	diagnostic, err := lspObject(value, "diagnostic")
	if err != nil {
		return nil, err
	}
	normalized := make(map[string]jsontext.Value, len(diagnostic)+2)
	for key, item := range diagnostic {
		normalized[key] = rawClone(item)
	}
	messageRaw, present := diagnostic["message"]
	if !present {
		return nil, failed("invalid LSP diagnostic message")
	}
	message, err := lspString(messageRaw, "diagnostic")
	if err != nil {
		return nil, err
	}
	if normalized["message"], err = rawValue(lspSafeText(message, lspMaxDisplayBytes)); err != nil {
		return nil, failed(err.Error())
	}
	rangeRaw, present := diagnostic["range"]
	if !present {
		return nil, failed("invalid LSP diagnostic range")
	}
	rangeValue, err := lspRange(rangeRaw, "diagnostic")
	if err != nil {
		return nil, err
	}
	if normalized["range"], err = rawValue(rangeValue); err != nil {
		return nil, failed(err.Error())
	}
	if relatedRaw, present := normalized["relatedInformation"]; present {
		if related, ok := rawArray(relatedRaw); ok {
			if len(related) > lspMaxDiagnostics {
				return nil, failed("LSP diagnostic has too much related information")
			}
			updated := make([]jsontext.Value, 0, len(related))
			for _, itemRaw := range related {
				item, ok := rawObject(itemRaw)
				if !ok {
					return nil, failed("invalid LSP related diagnostic")
				}
				relatedMessage, ok := rawString(item["message"])
				if !ok {
					return nil, failed("invalid LSP related diagnostic message")
				}
				item["message"], _ = rawValue(lspSafeText(relatedMessage, lspMaxDisplayBytes))
				encoded, err := rawValue(item)
				if err != nil {
					return nil, failed(err.Error())
				}
				updated = append(updated, encoded)
			}
			normalized["relatedInformation"], _ = rawValue(updated)
		}
	}
	return normalized, nil
}

func lspDiagnosticItems(value jsontext.Value) (any, error) {
	items, ok := rawArray(value)
	if !ok {
		return nil, failed("invalid LSP diagnostic items")
	}
	if len(items) > lspMaxDiagnostics {
		return nil, failed("LSP returned more than %d diagnostics", lspMaxDiagnostics)
	}
	normalized := make([]any, 0, len(items))
	for _, item := range items {
		diagnostic, err := lspDiagnostic(item)
		if err != nil {
			return nil, err
		}
		normalized = append(normalized, diagnostic)
	}
	return normalized, nil
}

func lspDiagnostics(value jsontext.Value) (any, error) {
	if value.Kind() == 'n' {
		return []any{}, nil
	}
	if value.Kind() == '[' {
		return lspDiagnosticItems(value)
	}
	report, err := lspObject(value, "diagnostic report")
	if err != nil {
		return nil, err
	}
	itemsRaw, present := report["items"]
	if !present {
		return nil, failed("invalid LSP diagnostic report")
	}
	items, err := lspDiagnosticItems(itemsRaw)
	if err != nil {
		return nil, err
	}
	return map[string]any{"kind": "full", "items": items}, nil
}

func lspTextEdit(value jsontext.Value) (map[string]any, error) {
	edit, err := lspObject(value, "text edit")
	if err != nil {
		return nil, err
	}
	newTextRaw, present := edit["newText"]
	if !present {
		return nil, failed("invalid LSP text edit")
	}
	newText, err := lspString(newTextRaw, "text edit")
	if err != nil {
		return nil, err
	}
	if len(newText) > lspMaxEditTextBytes || strings.ContainsRune(newText, 0) {
		return nil, failed("LSP text edit is oversized or contains NUL")
	}
	rangeRaw, present := edit["range"]
	if !present {
		return nil, failed("invalid LSP text edit range")
	}
	rangeValue, err := lspRange(rangeRaw, "text edit")
	if err != nil {
		return nil, err
	}
	return map[string]any{"range": rangeValue, "newText": newText}, nil
}

func lspFormatting(value jsontext.Value) (any, error) {
	if value.Kind() == 'n' {
		return []any{}, nil
	}
	edits, ok := rawArray(value)
	if !ok {
		return nil, failed("invalid LSP formatting payload")
	}
	if len(edits) > lspMaxFormatEdits {
		return nil, failed("LSP returned more than %d formatting edits", lspMaxFormatEdits)
	}
	normalized := make([]any, 0, len(edits))
	for _, raw := range edits {
		edit, err := lspTextEdit(raw)
		if err != nil {
			return nil, err
		}
		normalized = append(normalized, edit)
	}
	return normalized, nil
}

func lspCollectRenameEdits(workspace, uri string, editsRaw jsontext.Value, changes map[string][]any, total *int) error {
	relative, err := lspWorkspaceRelative(workspace, uri)
	if err != nil {
		return err
	}
	if _, present := changes[relative]; !present && len(changes) >= lspMaxRenameFiles {
		return failed("rename preview touches more than %d files", lspMaxRenameFiles)
	}
	edits, ok := rawArray(editsRaw)
	if !ok {
		return failed("invalid LSP rename edits")
	}
	if *total+len(edits) > lspMaxRenameEdits {
		return failed("rename preview contains more than %d edits", lspMaxRenameEdits)
	}
	normalized := make([]any, 0, len(edits))
	for _, raw := range edits {
		edit, err := lspTextEdit(raw)
		if err != nil {
			return err
		}
		normalized = append(normalized, edit)
	}
	*total += len(normalized)
	changes[relative] = append(changes[relative], normalized...)
	return nil
}

func lspRename(value jsontext.Value, workspace string) (any, error) {
	changes := map[string][]any{}
	total := 0
	if value.Kind() != 'n' {
		edit, err := lspObject(value, "rename")
		if err != nil {
			return nil, err
		}
		_, hasChanges := edit["changes"]
		_, hasDocumentChanges := edit["documentChanges"]
		if hasChanges && hasDocumentChanges {
			return nil, failed("rename preview must not return both changes and documentChanges")
		}
		if changeMapRaw, present := edit["changes"]; present {
			changeMap, err := lspObject(changeMapRaw, "rename changes")
			if err != nil {
				return nil, err
			}
			keys := make([]string, 0, len(changeMap))
			for uri := range changeMap {
				keys = append(keys, uri)
			}
			slices.Sort(keys)
			for _, uri := range keys {
				if err := lspCollectRenameEdits(workspace, uri, changeMap[uri], changes, &total); err != nil {
					return nil, err
				}
			}
		} else if documentChangesRaw, present := edit["documentChanges"]; present {
			documentChanges, ok := rawArray(documentChangesRaw)
			if !ok {
				return nil, failed("invalid LSP rename documentChanges")
			}
			for _, changeRaw := range documentChanges {
				change, err := lspObject(changeRaw, "rename document change")
				if err != nil {
					return nil, err
				}
				documentRaw, present := change["textDocument"]
				document, ok := rawObject(documentRaw)
				if !present || !ok {
					return nil, failed("rename preview only supports text edits, not file create/rename/delete")
				}
				uriRaw, present := document["uri"]
				if !present {
					return nil, failed("invalid LSP rename document URI")
				}
				uri, err := lspString(uriRaw, "rename document URI")
				if err != nil {
					return nil, err
				}
				editsRaw, present := change["edits"]
				if !present {
					return nil, failed("invalid LSP rename document edits")
				}
				if err := lspCollectRenameEdits(workspace, uri, editsRaw, changes, &total); err != nil {
					return nil, err
				}
			}
		}
	}
	outputChanges := make(map[string]any, len(changes))
	for key, edits := range changes {
		outputChanges[key] = edits
	}
	return map[string]any{
		"preview": true, "changes": outputChanges, "file_count": len(changes), "edit_count": total,
	}, nil
}

func lspBoundedPayload(value any) error {
	data, err := json.Marshal(value, json.Deterministic(true))
	if err != nil {
		return failed("invalid LSP result JSON: " + err.Error())
	}
	if len(data) > lspMaxPayloadBytes {
		return failed("LSP result exceeds %d bytes; narrow the request", lspMaxPayloadBytes)
	}
	return nil
}

func lspValidateQuery(query string) error {
	if query == "" || strings.TrimSpace(query) != query || len(query) > lspMaxQueryBytes || hasControl(query) {
		return denied("workspace_symbols requires a trimmed query of 1-256 bytes without control characters")
	}
	return nil
}

func lspValidateNewName(newName string) error {
	if newName == "" || strings.TrimSpace(newName) != newName || len(newName) > lspMaxNewNameBytes || hasControl(newName) {
		return denied("rename requires a trimmed new_name of 1-256 bytes without control characters")
	}
	return nil
}

func lspValidAction(action string) bool {
	return action != "" && lspMethod(action) != ""
}

func lspNormalizeAction(action string) string {
	if action == "symbols" {
		return "document_symbols"
	}
	return action
}

func lspValidateFields(program string, arguments []string, language, action, query, newName string) error {
	if !filepath.IsAbs(program) || len(arguments) > 128 || len(language) == 0 || len(language) > 128 || !lspValidAction(action) {
		return denied("invalid approved LSP command")
	}
	for _, argument := range arguments {
		if len(argument) > 4096 || strings.ContainsRune(argument, 0) {
			return denied("invalid approved LSP command")
		}
	}
	switch action {
	case "workspace_symbols":
		if err := lspValidateQuery(query); err != nil {
			return err
		}
	case "rename":
		if err := lspValidateNewName(newName); err != nil {
			return err
		}
	}
	if action != "workspace_symbols" && query != "" {
		return denied("query is only valid for workspace_symbols")
	}
	if action != "rename" && newName != "" {
		return denied("new_name is only valid for rename")
	}
	return nil
}

func lspValidatePosition(text string, line, character uint32) error {
	lines := strings.Split(text, "\n")
	if uint64(line) >= uint64(len(lines)) {
		return failed("LSP line is out of range")
	}
	selected := lines[line]
	units := uint32(0)
	valid := character == 0
	for _, letter := range selected {
		if letter <= 0xffff {
			units++
		} else {
			units += 2
		}
		valid = valid || units == character
	}
	if valid {
		return nil
	}
	return failed("LSP position is not a UTF-16 boundary")
}

func lspNormalizeResult(action string, result jsontext.Value, workspace string) (any, bool, error) {
	switch action {
	case "definition", "references", "implementation", "type_definition":
		value, err := lspLocations(result)
		return value, false, err
	case "hover":
		value, err := lspHover(result)
		return value, false, err
	case "document_symbols":
		value, err := lspDocumentSymbols(result)
		return value, false, err
	case "diagnostics":
		value, err := lspDiagnostics(result)
		return value, false, err
	case "signature_help":
		value, err := lspSignatureHelp(result)
		return value, false, err
	case "workspace_symbols":
		return lspWorkspaceSymbols(result)
	case "formatting":
		value, err := lspFormatting(result)
		return value, false, err
	case "rename":
		value, err := lspRename(result, workspace)
		return value, false, err
	}
	return nil, false, failed("invalid LSP action")
}

func lspOutput(action string, result jsontext.Value, workspace, query string) (Output, error) {
	normalized, truncated, err := lspNormalizeResult(action, result, workspace)
	if err != nil {
		return Output{}, err
	}
	if !truncated {
		if err := lspBoundedPayload(normalized); err != nil {
			return Output{}, err
		}
	}
	value := map[string]any{
		"backend": "lsp", "action": action, "document_version": 1,
		"position_encoding": "utf-16", "result": normalized,
	}
	if action == "workspace_symbols" {
		value["query"] = query
		if truncated {
			value["truncated"] = true
		}
	}
	if action == "rename" {
		value["preview"] = true
	}
	text, err := json.Marshal(value, json.Deterministic(true))
	if err != nil {
		return Output{}, failed(err.Error())
	}
	if len(text) > lspMaxOutputBytes {
		return Output{}, failed("LSP result exceeds %d bytes; narrow the request", lspMaxOutputBytes)
	}
	return Output{Stdout: string(text)}, nil
}

func lspServerError(inner error, stderr string, closed bool) error {
	if stderr == "" {
		if !closed {
			stderr = "stderr did not close after process cleanup"
		} else {
			return inner
		}
	}
	return failed(fmt.Sprintf("language server failed: %s; stderr: %s", inner.Error(), stderr))
}

func lspContextFailure(ctx context.Context, err error) error {
	if ctx.Err() == nil && !errors.Is(err, context.Canceled) && !errors.Is(err, context.DeadlineExceeded) {
		return nil
	}
	if context.Cause(ctx) == errLSPTimeout {
		return failed("LSP request timed out")
	}
	return ErrCancelled
}

func lspReuseServer(pooled *lspServer, warning *string) *lspServer {
	if pooled == nil {
		return nil
	}
	if time.Since(pooled.lastUsed) >= lspIdleTimeout {
		pooled.close()
		return nil
	}
	if pooled.exited() {
		stderr, _ := pooled.stopAndExcerpt()
		*warning = lspRestartWarning(stderr)
		return nil
	}
	return pooled
}

func lspSessionRun(ctx context.Context, profile *Profile, pool *lspPool, key lspPoolKey, operation Operation,
	action, path, workspace, document, root, language, text string, line, character uint32, query, newName string) (Output, error) {
	pool.mu.Lock()
	warning, hasWarning := pool.warnings[key]
	if hasWarning {
		delete(pool.warnings, key)
	}
	pooled := pool.sessions[key]
	delete(pool.sessions, key)
	pool.mu.Unlock()
	warningText := ""
	if hasWarning {
		warningText = warning
	}
	server := lspReuseServer(pooled, &warningText)
	if server == nil {
		started, err := lspSpawn(profile, key)
		if err != nil {
			if contextError := lspContextFailure(ctx, err); contextError != nil {
				return Output{}, contextError
			}
			return Output{}, err
		}
		server = started
		if err := server.initialize(ctx, root); err != nil {
			if contextError := lspContextFailure(ctx, err); contextError != nil {
				server.stopAndExcerpt()
				return Output{}, contextError
			}
			stderr, _ := server.stopAndExcerpt()
			return Output{}, lspServerError(err, stderr, true)
		}
	}
	result, err := server.request(ctx, action, document, language, text, line, character, query, newName)
	if err != nil {
		if contextError := lspContextFailure(ctx, err); contextError != nil {
			server.stopAndExcerpt()
			return Output{}, contextError
		}
		stderr, closed := server.stopAndExcerpt()
		pool.mu.Lock()
		pool.warnings[key] = lspRestartWarning(stderr)
		pool.mu.Unlock()
		return Output{}, lspServerError(err, stderr, closed)
	}
	if current, sourceErr := lspSource(path); sourceErr != nil || current != text {
		server.stopAndExcerpt()
		if sourceErr != nil {
			return Output{}, sourceErr
		}
		return Output{}, failed("LSP source changed during the request; result is stale")
	}
	output, err := lspOutput(action, result, workspace, query)
	if err != nil {
		server.stopAndExcerpt()
		return Output{}, err
	}
	if ctx.Err() != nil {
		server.stopAndExcerpt()
		if contextError := lspContextFailure(ctx, ctx.Err()); contextError != nil {
			return Output{}, contextError
		}
		return Output{}, ErrCancelled
	}
	excerpt := server.takeStderr()
	if excerpt != "" {
		output.Stderr = lspAppendStderr(output.Stderr, excerpt)
	}
	if warningText != "" {
		output.Stderr = lspAppendStderr(output.Stderr, warningText)
	}
	server.lastUsed = time.Now()
	pool.mu.Lock()
	pool.scheduleIdle(server, key)
	pool.sessions[key] = server
	pool.mu.Unlock()
	return output, nil
}

func runLSP(ctx, lifetime context.Context, profile *Profile, operation Operation, pool *lspPool) (Output, error) {
	if operation.Kind != OpLSP {
		return Output{}, failed("invalid LSP operation")
	}
	if ctx.Err() != nil || lifetime.Err() != nil {
		return Output{}, ErrCancelled
	}
	action := lspNormalizeAction(operation.Action)
	query := operation.Query
	newName := operation.NewName
	if err := lspValidateFields(operation.Program, operation.Arguments, operation.Language, action, query, newName); err != nil {
		return Output{}, err
	}
	path, err := ResolvePath(profile, operation.Path, false)
	if err != nil {
		return Output{}, ioFailure(err)
	}
	text, err := lspSource(path)
	if err != nil {
		return Output{}, err
	}
	if lspUsesPosition(action) {
		if err := lspValidatePosition(text, operation.Line, operation.Character); err != nil {
			return Output{}, err
		}
	}
	workspace, err := canonical(profile.Workspace)
	if err != nil {
		return Output{}, ioFailure(err)
	}
	document, err := lspURI(path)
	if err != nil {
		return Output{}, err
	}
	root, err := lspURI(workspace)
	if err != nil {
		return Output{}, err
	}
	key := lspPoolKey{workspace: workspace, program: operation.Program, arguments: lspEncodeArguments(operation.Arguments)}
	requestCtx, cancel := context.WithCancelCause(ctx)
	defer cancel(nil)
	stopLifetime := context.AfterFunc(lifetime, func() { cancel(ErrCancelled) })
	defer stopLifetime()
	stopTimer := time.AfterFunc(lspRequestTimeout, func() { cancel(errLSPTimeout) })
	defer stopTimer.Stop()
	return lspSessionRun(requestCtx, profile, pool, key, operation, action, path, workspace,
		document, root, operation.Language, text, operation.Line, operation.Character, query, newName)
}
