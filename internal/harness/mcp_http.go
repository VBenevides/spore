package harness

// Bounded Streamable HTTP client for reviewed MCP endpoints.

import (
	"bytes"
	"context"
	"crypto/tls"
	"encoding/json/jsontext"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/netip"
	"net/url"
	"sort"
	"strconv"
	"strings"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/VBenevides/spore/internal/cleanup"
	"github.com/VBenevides/spore/internal/harness/trust"
	"github.com/VBenevides/spore/internal/protocol"
	"github.com/VBenevides/spore/internal/sandbox"
)

const (
	mcpHTTPRequestLimit   = 32_768
	mcpHTTPFrameLimit     = 65_536
	mcpHTTPResponseLimit  = 262_144
	mcpHTTPMessageLimit   = 64
	mcpHTTPSseEventLimit  = 256
	mcpHTTPRedirectLimit  = 3
	mcpHTTPOperationLimit = 10 * time.Second
	mcpHTTPRequestTimeout = 5 * time.Second
	mcpHTTPCleanupTimeout = time.Second
)

var mcpHTTPRequests = make(chan struct{}, 4)

type mcpHTTPApprovedEndpoint struct {
	url                 *url.URL
	configurationSHA256 string
}

type mcpHTTPRequest struct {
	action         string
	tool           *string
	arguments      jsontext.Value
	expectedSchema jsontext.Value
	uri            string
	prompt         string
}

type mcpHTTPAdmission int

const (
	mcpHTTPPublic mcpHTTPAdmission = iota
	mcpHTTPLoopback
)

type httpCommand struct {
	protocol.Closed
	URL string `json:"url"`
}

type mcpHTTPLimits struct {
	frame    int
	response int
}

func mcpHTTPLimitsFor(action string) mcpHTTPLimits {
	switch action {
	case "tools", "call":
		return mcpHTTPLimits{mcpHTTPFrameLimit, mcpHTTPResponseLimit}
	case "read_resource", "resources", "prompts":
		return mcpHTTPLimits{524_288, 786_432}
	case "get_prompt":
		return mcpHTTPLimits{524_288, mcpHTTPResponseLimit}
	}
	return mcpHTTPLimits{mcpHTTPFrameLimit, mcpHTTPResponseLimit}
}

func mcpHTTPEndpoint(project, configuration string, approvals []trust.Approval, name string) (*mcpHTTPApprovedEndpoint, error) {
	if name == "" || len(name) > 64 {
		return nil, mcpDenied("invalid MCP HTTP server identity")
	}
	_, data, digest, err := trust.ApprovedBytes(project, configuration, approvals)
	if err != nil {
		return nil, mcpDenied("MCP HTTP configuration is not approved: " + err.Error())
	}
	var config struct {
		protocol.Closed
		MCPHTTP map[string]httpCommand `json:"mcp_http" wire:"default"`
	}
	if err := protocol.Decode(data, &config); err != nil {
		return nil, mcpDenied("invalid approved MCP HTTP configuration")
	}
	command, present := config.MCPHTTP[name]
	if !present {
		return nil, mcpDenied("MCP HTTP server is absent from approved configuration")
	}
	target, err := mcpValidateHTTPURL(command.URL, mcpHTTPPublic)
	if err != nil {
		return nil, err
	}
	return &mcpHTTPApprovedEndpoint{url: target, configurationSHA256: digest}, nil
}

func mcpHTTPIsNumericLabel(label string) bool {
	if rest, ok := strings.CutPrefix(label, "0x"); ok {
		_, err := strconv.ParseUint("0"+rest, 16, 64)
		return err == nil || errors.Is(err, strconv.ErrRange)
	}
	return label != "" && strings.Trim(label, "0123456789") == ""
}

func mcpValidatePublicHTTPS(target *url.URL) error {
	if strings.ToLower(target.Scheme) != "https" || target.Hostname() == "" {
		return mcpDenied("MCP HTTP requires public HTTPS on port 443 without credentials")
	}
	port := target.Port()
	if port != "" {
		number, err := strconv.ParseUint(port, 10, 16)
		if err != nil || number != 443 {
			return mcpDenied("MCP HTTP requires public HTTPS on port 443 without credentials")
		}
	}
	host := strings.Trim(target.Hostname(), "[]")
	host = strings.TrimRight(host, ".")
	if address, err := netip.ParseAddr(host); err == nil {
		if !publicAddress(address) {
			return mcpDenied("MCP HTTP endpoint targets a private or reserved address")
		}
		return nil
	}
	lower := strings.ToLower(host)
	if lower == "localhost" || strings.HasSuffix(lower, ".localhost") {
		return mcpDenied("MCP HTTP endpoint uses a local hostname")
	}
	if !strings.Contains(host, ".") {
		return mcpDenied("MCP HTTP endpoint uses a local hostname")
	}
	last := host[strings.LastIndexByte(host, '.')+1:]
	if mcpHTTPIsNumericLabel(last) || strings.HasPrefix(last, "0x") {
		return mcpDenied("MCP HTTP endpoint targets a private or reserved address")
	}
	return nil
}

func mcpValidateHTTPURL(input string, admission mcpHTTPAdmission) (*url.URL, error) {
	if input == "" || len(input) > 2048 || strings.ContainsFunc(input, unicode.IsControl) {
		return nil, mcpDenied("invalid bounded MCP HTTP endpoint URL")
	}
	target, err := url.Parse(input)
	if err != nil || target.Scheme == "" || target.Opaque != "" || !utf8.ValidString(input) {
		return nil, mcpDenied("invalid MCP HTTP endpoint URL")
	}
	if target.User != nil {
		return nil, mcpDenied("MCP HTTP endpoint URLs cannot contain credentials")
	}
	if target.RawQuery != "" || target.ForceQuery || target.Fragment != "" || target.RawFragment != "" ||
		strings.ContainsAny(input, "?#") {
		return nil, mcpDenied("MCP HTTP endpoint URLs cannot contain a query or fragment")
	}
	switch admission {
	case mcpHTTPPublic:
		if err := mcpValidatePublicHTTPS(target); err != nil {
			return nil, err
		}
	case mcpHTTPLoopback:
		if strings.ToLower(target.Scheme) != "http" || target.Hostname() != "127.0.0.1" || target.Port() == "" {
			return nil, mcpDenied("test MCP HTTP endpoints must use loopback HTTP")
		}
		if _, err := strconv.ParseUint(target.Port(), 10, 16); err != nil {
			return nil, mcpDenied("test MCP HTTP endpoints must use loopback HTTP")
		}
	}
	return target, nil
}

func mcpHTTPPort(target *url.URL, admission mcpHTTPAdmission) (uint16, error) {
	if target.Port() != "" {
		port, err := strconv.ParseUint(target.Port(), 10, 16)
		if err != nil || port == 0 {
			return 0, mcpDenied("invalid MCP HTTP endpoint port")
		}
		return uint16(port), nil
	}
	if admission == mcpHTTPPublic {
		return 443, nil
	}
	return 0, mcpDenied("test MCP HTTP endpoint lacks a port")
}

func mcpHTTPOrigin(target *url.URL, admission mcpHTTPAdmission) string {
	port, _ := mcpHTTPPort(target, admission)
	return strings.ToLower(target.Scheme) + "://" + strings.ToLower(target.Hostname()) + ":" + strconv.Itoa(int(port))
}

func mcpHTTPRedirectTarget(current *url.URL, location string, admission mcpHTTPAdmission) (*url.URL, error) {
	relative, err := url.Parse(location)
	if err != nil {
		return nil, mcpDenied("MCP HTTP redirect has an invalid location")
	}
	next, err := mcpValidateHTTPURL(current.ResolveReference(relative).String(), admission)
	if err != nil {
		return nil, err
	}
	if mcpHTTPOrigin(next, admission) != mcpHTTPOrigin(current, admission) {
		return nil, mcpDenied("MCP HTTP redirect changed origin")
	}
	return next, nil
}

func mcpHTTPAddresses(ctx context.Context, target *url.URL, admission mcpHTTPAdmission) ([]netip.AddrPort, error) {
	port, err := mcpHTTPPort(target, admission)
	if err != nil {
		return nil, err
	}
	if admission == mcpHTTPLoopback {
		return []netip.AddrPort{netip.AddrPortFrom(netip.MustParseAddr("127.0.0.1"), port)}, nil
	}
	host := strings.Trim(target.Hostname(), "[]")
	if address, err := netip.ParseAddr(host); err == nil {
		if !publicAddress(address) {
			return nil, mcpDenied("MCP HTTP DNS target includes private, reserved, or excessive addresses")
		}
		return []netip.AddrPort{netip.AddrPortFrom(address.Unmap(), port)}, nil
	}
	lookupCtx, cancel := context.WithTimeout(ctx, 2*time.Second)
	defer cancel()
	addresses, err := net.DefaultResolver.LookupNetIP(lookupCtx, "ip", host)
	if lookupCtx.Err() != nil && ctx.Err() == nil {
		return nil, mcpFailed("MCP HTTP DNS deadline exceeded")
	}
	if err != nil {
		if ctx.Err() != nil {
			return nil, sandbox.ErrCancelled
		}
		return nil, mcpFailed("MCP HTTP DNS failed: " + err.Error())
	}
	if len(addresses) == 0 || len(addresses) > 32 {
		return nil, mcpDenied("MCP HTTP DNS target includes private, reserved, or excessive addresses")
	}
	out := make([]netip.AddrPort, 0, len(addresses))
	for _, address := range addresses {
		address = address.Unmap()
		if !publicAddress(address) {
			return nil, mcpDenied("MCP HTTP DNS target includes private, reserved, or excessive addresses")
		}
		out = append(out, netip.AddrPortFrom(address, port))
	}
	sort.Slice(out, func(i, j int) bool { return out[i].String() < out[j].String() })
	return out, nil
}

type mcpHTTPConnection struct {
	host      string
	addresses []netip.AddrPort
	client    *http.Client
}

func mcpHTTPNewClient(host string, addresses []netip.AddrPort, admission mcpHTTPAdmission) (*http.Client, error) {
	dial := func(ctx context.Context, network, _ string) (net.Conn, error) {
		var last error
		for _, address := range addresses {
			connection, err := (&net.Dialer{}).DialContext(ctx, network, address.String())
			if err == nil {
				return connection, nil
			}
			last = err
		}
		if last == nil {
			last = errors.New("no admitted addresses")
		}
		return nil, last
	}
	transport := &http.Transport{
		Proxy:               nil,
		DisableCompression:  true,
		ForceAttemptHTTP2:   false,
		MaxIdleConnsPerHost: 2,
		IdleConnTimeout:     30 * time.Second,
		DialContext:         dial,
	}
	if admission == mcpHTTPPublic {
		transport.TLSClientConfig = &tls.Config{ServerName: host}
	}
	return &http.Client{
		Transport: transport,
		Timeout:   mcpHTTPRequestTimeout,
		CheckRedirect: func(*http.Request, []*http.Request) error {
			return http.ErrUseLastResponse
		},
	}, nil
}

func (c *mcpHTTPConnection) getClient(ctx context.Context, target *url.URL, admission mcpHTTPAdmission) (*http.Client, error) {
	host := target.Hostname()
	addresses, err := mcpHTTPAddresses(ctx, target, admission)
	if err != nil {
		return nil, err
	}
	sort.Slice(addresses, func(i, j int) bool { return addresses[i].String() < addresses[j].String() })
	if c.client != nil && c.host == host && len(c.addresses) == len(addresses) {
		same := true
		for index := range addresses {
			if addresses[index] != c.addresses[index] {
				same = false
				break
			}
		}
		if same {
			return c.client, nil
		}
	}
	if c.client != nil {
		c.close()
	}
	client, err := mcpHTTPNewClient(host, addresses, admission)
	if err != nil {
		return nil, mcpFailed(err.Error())
	}
	c.host, c.addresses, c.client = host, addresses, client
	return client, nil
}

func (c *mcpHTTPConnection) close() {
	if c.client != nil {
		if transport, ok := c.client.Transport.(interface{ CloseIdleConnections() }); ok {
			transport.CloseIdleConnections()
		}
	}
	c.client, c.host, c.addresses = nil, "", nil
}

func mcpHTTPSessionID(response *http.Response) (string, bool, error) {
	values := response.Header.Values("Mcp-Session-Id")
	if len(values) == 0 {
		return "", false, nil
	}
	id := values[0]
	if id == "" || len(id) > 256 {
		return "", false, mcpFailed("MCP HTTP returned an invalid session identifier")
	}
	for _, b := range []byte(id) {
		if b < 0x21 || b > 0x7e {
			return "", false, mcpFailed("MCP HTTP returned an invalid session identifier")
		}
	}
	return id, true, nil
}

func mcpHTTPContentType(response *http.Response) string {
	value := response.Header.Get("Content-Type")
	if at := strings.IndexByte(value, ';'); at >= 0 {
		value = value[:at]
	}
	return strings.ToLower(strings.TrimSpace(value))
}

func mcpHTTPInspect(value jsontext.Value, expected uint64) (jsontext.Value, bool, error) {
	object, ok := parseObject(value)
	if !ok {
		return nil, false, mcpFailed("invalid MCP HTTP JSON-RPC envelope")
	}
	version, ok := objectString(object, "jsonrpc")
	if !ok || version != "2.0" {
		return nil, false, mcpFailed("invalid MCP HTTP JSON-RPC envelope")
	}
	if _, hasMethod := object["method"]; hasMethod {
		if _, hasID := object["id"]; hasID {
			return nil, false, mcpFailed("MCP HTTP server requested an unsupported client capability")
		}
		method, _ := objectString(object, "method")
		switch method {
		case "notifications/tools/list_changed", "notifications/resources/list_changed", "notifications/prompts/list_changed":
			return nil, false, mcpFailed("MCP catalog changed during request")
		}
		return nil, false, nil
	}
	id, ok := objectUint(object, "id")
	if !ok || id != expected {
		return nil, false, mcpFailed("unexpected MCP HTTP response identity")
	}
	if _, present := object["error"]; present {
		return nil, false, mcpFailed("MCP HTTP server rejected request; no automatic replay")
	}
	result, present := object["result"]
	if !present {
		return nil, false, mcpFailed("MCP HTTP response lacks result")
	}
	return result.Clone(), true, nil
}

func mcpHTTPReadJSON(response *http.Response, expected uint64, frameLimit int) (jsontext.Value, error) {
	if response.ContentLength > int64(frameLimit) {
		return nil, mcpFailed("MCP HTTP response frame exceeds budget")
	}
	data, err := io.ReadAll(io.LimitReader(response.Body, int64(frameLimit)+1))
	if err != nil {
		return nil, mcpFailed("MCP HTTP body failed: " + mcpHTTPTransportError(err))
	}
	if len(data) > frameLimit {
		return nil, mcpFailed("MCP HTTP response frame exceeds budget")
	}
	value := jsontext.Value(data)
	if !value.IsValid() {
		return nil, mcpFailed("invalid MCP HTTP JSON response")
	}
	result, present, err := mcpHTTPInspect(value.Clone(), expected)
	if err != nil {
		return nil, err
	}
	if !present {
		return nil, mcpFailed("MCP HTTP response lacked a result")
	}
	return result, nil
}

func mcpHTTPTransportError(err error) string {
	var urlError *url.Error
	if errors.As(err, &urlError) {
		return urlError.Err.Error()
	}
	return err.Error()
}

type mcpSSEParser struct {
	line       []byte
	data       []byte
	event      []byte
	hasData    bool
	messages   int
	frameLimit int
}

func newMCPSSEParser(frameLimit int) *mcpSSEParser {
	return &mcpSSEParser{frameLimit: frameLimit}
}

func (p *mcpSSEParser) dispatch(events *[]jsontext.Value) error {
	if p.hasData {
		p.messages++
		if p.messages > mcpHTTPMessageLimit {
			return mcpFailed("MCP HTTP message limit exceeded")
		}
		if len(p.event) == 0 || string(p.event) == "message" {
			value := jsontext.Value(append([]byte(nil), p.data...))
			if !value.IsValid() {
				return mcpFailed("invalid MCP HTTP stream JSON")
			}
			*events = append(*events, value.Clone())
		}
	}
	p.data = p.data[:0]
	p.event = p.event[:0]
	p.hasData = false
	return nil
}

func (p *mcpSSEParser) field(line []byte) error {
	strip := func(prefix string) ([]byte, bool) {
		if !bytes.HasPrefix(line, []byte(prefix)) {
			return nil, false
		}
		field := line[len(prefix):]
		if len(field) > 0 && field[0] == ' ' {
			field = field[1:]
		}
		return field, true
	}
	if field, ok := strip("data:"); ok {
		if p.hasData {
			p.data = append(p.data, '\n')
		}
		if len(p.data)+len(field) > p.frameLimit {
			return mcpFailed("MCP HTTP stream frame exceeds budget")
		}
		p.data = append(p.data, field...)
		p.hasData = true
		return nil
	}
	if field, ok := strip("event:"); ok {
		if len(field) > mcpHTTPSseEventLimit {
			return mcpFailed("MCP HTTP stream event exceeds budget")
		}
		p.event = append(p.event[:0], field...)
		return nil
	}
	if bytes.HasPrefix(line, []byte(":")) || bytes.HasPrefix(line, []byte("id:")) || bytes.HasPrefix(line, []byte("retry:")) {
		return nil
	}
	return mcpFailed("unsupported MCP HTTP stream field")
}

func (p *mcpSSEParser) endLine(events *[]jsontext.Value) error {
	if len(p.line) > 0 && p.line[len(p.line)-1] == '\r' {
		p.line = p.line[:len(p.line)-1]
	}
	if len(p.line) == 0 {
		return p.dispatch(events)
	}
	line := append([]byte(nil), p.line...)
	if err := p.field(line); err != nil {
		return err
	}
	p.line = p.line[:0]
	return nil
}

func (p *mcpSSEParser) push(data []byte, events *[]jsontext.Value) error {
	for _, b := range data {
		if b == '\n' {
			if err := p.endLine(events); err != nil {
				return err
			}
			continue
		}
		p.line = append(p.line, b)
		if len(p.line) > p.frameLimit {
			return mcpFailed("MCP HTTP stream line exceeds budget")
		}
	}
	return nil
}

func mcpHTTPReadStream(response *http.Response, expected uint64, limits mcpHTTPLimits) (jsontext.Value, error) {
	parser := newMCPSSEParser(limits.frame)
	total := 0
	buffer := make([]byte, 32*1024)
	for {
		read, err := response.Body.Read(buffer)
		if read > 0 {
			total += read
			if total > limits.response {
				return nil, mcpFailed("MCP HTTP response budget exceeded")
			}
			var events []jsontext.Value
			if pushErr := parser.push(buffer[:read], &events); pushErr != nil {
				return nil, pushErr
			}
			for _, event := range events {
				result, present, inspectErr := mcpHTTPInspect(event, expected)
				if inspectErr != nil {
					return nil, inspectErr
				}
				if present {
					return result, nil
				}
			}
		}
		if err == io.EOF {
			break
		}
		if err != nil {
			return nil, mcpFailed("MCP HTTP stream failed: " + mcpHTTPTransportError(err))
		}
	}
	return nil, mcpFailed("MCP HTTP stream ended without a response")
}

func mcpHTTPReadReply(response *http.Response, requestID uint64, limits mcpHTTPLimits) (jsontext.Value, error) {
	switch mcpHTTPContentType(response) {
	case "application/json":
		return mcpHTTPReadJSON(response, requestID, limits.frame)
	case "text/event-stream":
		return mcpHTTPReadStream(response, requestID, limits)
	}
	return nil, mcpDenied("unsupported MCP HTTP response content type")
}

type mcpHTTPReply struct {
	result     jsontext.Value
	session    string
	hasSession bool
}

type mcpHTTPSession struct {
	connection  mcpHTTPConnection
	endpoint    *url.URL
	admission   mcpHTTPAdmission
	session     string
	hasSession  bool
	initialized bool
	limits      mcpHTTPLimits
}

func (s *mcpHTTPSession) updateSession(reply mcpHTTPReply) error {
	if reply.hasSession {
		if s.hasSession && s.session != reply.session {
			return mcpFailed("MCP HTTP session identity changed")
		}
		s.session, s.hasSession = reply.session, true
	}
	return nil
}

func (s *mcpHTTPSession) send(ctx context.Context, body []byte, requestID *uint64, replaySafe bool) (mcpHTTPReply, error) {
	var none mcpHTTPReply
	if len(body) > mcpHTTPRequestLimit {
		return none, mcpDenied("MCP HTTP request exceeds budget")
	}
	if ctx.Err() != nil {
		return none, sandbox.ErrCancelled
	}
	for redirect := 0; redirect <= mcpHTTPRedirectLimit; redirect++ {
		client, err := s.connection.getClient(ctx, s.endpoint, s.admission)
		if err != nil {
			return none, err
		}
		request, err := http.NewRequestWithContext(ctx, http.MethodPost, s.endpoint.String(), bytes.NewReader(body))
		if err != nil {
			return none, mcpFailed("MCP HTTP request failed: " + mcpHTTPTransportError(err))
		}
		request.Header.Set("User-Agent", "spore-mcp/0.1")
		request.Header.Set("Content-Type", "application/json")
		request.Header.Set("Accept", "application/json, text/event-stream")
		if replaySafe {
			// A zero-length header value enables Transport's stale-connection
			// retry without sending a key. Never mark tool calls replayable.
			request.Header["Idempotency-Key"] = []string{}
		}
		if s.initialized {
			request.Header.Set("MCP-Protocol-Version", mcpProtocolVersion)
		}
		if s.hasSession {
			request.Header.Set("Mcp-Session-Id", s.session)
		}
		response, err := client.Do(request)
		if err != nil {
			if ctx.Err() != nil {
				return none, sandbox.ErrCancelled
			}
			return none, mcpFailed("MCP HTTP request failed: " + mcpHTTPTransportError(err))
		}
		if response.StatusCode >= 300 && response.StatusCode < 400 {
			closeBoundedBody(response)
			if redirect == mcpHTTPRedirectLimit {
				return none, mcpFailed("MCP HTTP redirect limit exceeded")
			}
			if response.StatusCode != 307 && response.StatusCode != 308 {
				return none, mcpFailed("MCP HTTP redirect requires an unsupported method change")
			}
			locations := response.Header.Values("Location")
			if len(locations) == 0 || !utf8.ValidString(locations[0]) ||
				strings.ContainsFunc(locations[0], func(r rune) bool { return r < 0x20 || r > 0x7e }) {
				return none, mcpFailed("MCP HTTP redirect lacks a valid location")
			}
			target, redirectErr := mcpHTTPRedirectTarget(s.endpoint, locations[0], s.admission)
			if redirectErr != nil {
				return none, redirectErr
			}
			s.endpoint = target
			continue
		}
		if response.StatusCode < 200 || response.StatusCode > 299 {
			closeBoundedBody(response)
			return none, mcpFailed(fmt.Sprintf("MCP HTTP endpoint returned status %d", response.StatusCode))
		}
		session, hasSession, sessionErr := mcpHTTPSessionID(response)
		if sessionErr != nil {
			closeBoundedBody(response)
			return none, sessionErr
		}
		if requestID == nil {
			closeBoundedBody(response)
			return mcpHTTPReply{session: session, hasSession: hasSession}, nil
		}
		result, readErr := mcpHTTPReadReply(response, *requestID, s.limits)
		cleanup.Close(response.Body)
		if readErr != nil {
			return none, readErr
		}
		return mcpHTTPReply{result: result, session: session, hasSession: hasSession}, nil
	}
	return none, mcpFailed("MCP HTTP redirect limit exceeded")
}

func closeBoundedBody(response *http.Response) {
	_, _ = io.Copy(io.Discard, io.LimitReader(response.Body, 64*1024))
	cleanup.Close(response.Body)
}

func (s *mcpHTTPSession) request(ctx context.Context, id uint64, method string, params any) (jsontext.Value, error) {
	body := mustJSON(map[string]any{"jsonrpc": "2.0", "id": id, "method": method, "params": params})
	reply, err := s.send(ctx, body, &id, method == "tools/list")
	if err != nil {
		return nil, err
	}
	if err := s.updateSession(reply); err != nil {
		return nil, err
	}
	return reply.result, nil
}

func (s *mcpHTTPSession) notify(ctx context.Context, method string, params any) error {
	body := mustJSON(map[string]any{"jsonrpc": "2.0", "method": method, "params": params})
	reply, err := s.send(ctx, body, nil, false)
	if err != nil {
		return err
	}
	return s.updateSession(reply)
}

func (s *mcpHTTPSession) terminate() {
	if !s.hasSession {
		return
	}
	ctx, cancel := context.WithTimeout(context.Background(), mcpHTTPCleanupTimeout)
	defer cancel()
	client, err := s.connection.getClient(ctx, s.endpoint, s.admission)
	if err != nil {
		return
	}
	request, err := http.NewRequestWithContext(ctx, http.MethodDelete, s.endpoint.String(), nil)
	if err != nil {
		return
	}
	request.Header.Set("User-Agent", "spore-mcp/0.1")
	request.Header.Set("Mcp-Session-Id", s.session)
	request.Header.Set("MCP-Protocol-Version", mcpProtocolVersion)
	// Session deletion is idempotent. Retry a stale pooled connection without
	// sending an idempotency header or replaying any tool operation.
	request.Header["Idempotency-Key"] = []string{}
	response, err := client.Do(request)
	if err != nil {
		return
	}
	closeBoundedBody(response)
}

func mcpHTTPValidateRequest(request mcpHTTPRequest) error {
	argsCompacted := request.arguments.Clone()
	argsEmpty := len(request.arguments) > 0 && argsCompacted.Compact() == nil && string(argsCompacted) == "{}"
	hasSchema := len(request.expectedSchema) > 0
	rejectListing := func(message string) error {
		if request.tool != nil || request.uri != "" || request.prompt != "" || !argsEmpty || hasSchema {
			return mcpDenied(message)
		}
		return nil
	}
	switch request.action {
	case "tools":
		return rejectListing("MCP tools listing does not accept call fields")
	case "call":
		if request.tool == nil {
			return mcpDenied("MCP call requires a tool")
		}
		if err := mcpValidateToolName(*request.tool); err != nil {
			return mcpDenied(strings.TrimPrefix(err.Error(), "execution denied: "))
		}
		if request.uri != "" || request.prompt != "" {
			return mcpDenied("MCP call does not accept uri or prompt")
		}
		if err := mcpValidateCallArguments(request.arguments); err != nil {
			return mcpDenied(strings.TrimPrefix(err.Error(), "execution denied: "))
		}
		if !hasSchema {
			return mcpDenied("MCP call requires the current listed schema")
		}
		return nil
	case "resources", "prompts":
		return rejectListing("MCP catalog listing does not accept call fields")
	case "read_resource":
		if request.tool != nil || request.prompt != "" || !argsEmpty || hasSchema {
			return mcpDenied("MCP resource read does not accept those fields")
		}
		if err := mcpValidateResourceURI(request.uri); err != nil {
			return mcpDenied(strings.TrimPrefix(err.Error(), "execution denied: "))
		}
		return nil
	case "get_prompt":
		if request.tool != nil || request.uri != "" || hasSchema {
			return mcpDenied("MCP prompt get does not accept those fields")
		}
		if err := mcpValidatePrompt(request.prompt); err != nil {
			return mcpDenied(strings.TrimPrefix(err.Error(), "execution denied: "))
		}
		if err := mcpValidatePromptArguments(request.arguments); err != nil {
			return mcpDenied(strings.TrimPrefix(err.Error(), "execution denied: "))
		}
		return nil
	}
	return mcpDenied("unknown MCP action")
}

func mcpHTTPCapability(action string, initialized jsontext.Value) bool {
	object, ok := parseObject(initialized)
	if !ok {
		return false
	}
	capabilities, ok := objectObject(object, "capabilities")
	if !ok {
		return false
	}
	field := "tools"
	switch action {
	case "resources", "read_resource":
		field = "resources"
	case "prompts", "get_prompt":
		field = "prompts"
	}
	_, ok = objectObject(capabilities, field)
	return ok
}

func mcpHTTPCheckCallResult(result jsontext.Value) error {
	object, ok := parseObject(result)
	if !ok {
		return mcpFailed("invalid MCP result content")
	}
	content, ok := objectArray(object, "content")
	if !ok {
		return mcpFailed("invalid MCP result content")
	}
	for _, itemRaw := range content {
		item, ok := parseObject(itemRaw)
		typeName, typeOK := objectString(item, "type")
		_, textOK := objectString(item, "text")
		if !ok || !typeOK || typeName != "text" || !textOK {
			return mcpFailed("unsupported MCP content type; no automatic replay")
		}
	}
	if flag, present := object["isError"]; present {
		if _, ok := valueBool(flag); !ok {
			return mcpFailed("invalid MCP isError flag")
		}
	}
	return nil
}

func mcpHTTPToolsAction(ctx context.Context, session *mcpHTTPSession, request mcpHTTPRequest) (jsontext.Value, error) {
	catalog, err := session.request(ctx, 2, "tools/list", map[string]any{})
	if err != nil {
		return nil, err
	}
	tools, err := mcpNormalizeTools(catalog)
	if err != nil {
		return nil, err
	}
	if request.tool == nil {
		return catalog, nil
	}
	var schema jsontext.Value
	for _, entryRaw := range tools {
		entry, _ := parseObject(entryRaw)
		name, _ := objectString(entry, "name")
		if name == *request.tool {
			schema = entryRaw
			break
		}
	}
	if schema == nil {
		return nil, mcpFailed("unknown MCP tool")
	}
	expected := request.expectedSchema.Clone()
	actual := schema.Clone()
	if len(request.expectedSchema) == 0 || expected.Canonicalize() != nil || actual.Canonicalize() != nil || !bytes.Equal(expected, actual) {
		return nil, mcpFailed("MCP schema changed; list again before calling")
	}
	result, err := session.request(ctx, 3, "tools/call", map[string]any{"name": *request.tool, "arguments": request.arguments})
	if err != nil {
		return nil, err
	}
	if err := mcpHTTPCheckCallResult(result); err != nil {
		return nil, err
	}
	return result, nil
}

func mcpHTTPRunAction(ctx context.Context, session *mcpHTTPSession, request mcpHTTPRequest) (jsontext.Value, error) {
	switch request.action {
	case "tools", "call":
		return mcpHTTPToolsAction(ctx, session, request)
	case "resources":
		return session.request(ctx, 2, "resources/list", map[string]any{})
	case "read_resource":
		return session.request(ctx, 2, "resources/read", map[string]any{"uri": request.uri})
	case "prompts":
		return session.request(ctx, 2, "prompts/list", map[string]any{})
	case "get_prompt":
		return session.request(ctx, 2, "prompts/get", map[string]any{"name": request.prompt, "arguments": request.arguments})
	}
	return nil, mcpDenied("unknown MCP action")
}

func mcpHTTPQuery(ctx context.Context, target *url.URL, admission mcpHTTPAdmission, request mcpHTTPRequest) (jsontext.Value, error) {
	if err := mcpHTTPValidateRequest(request); err != nil {
		return nil, err
	}
	select {
	case mcpHTTPRequests <- struct{}{}:
		defer func() { <-mcpHTTPRequests }()
	default:
		return nil, mcpDenied("MCP HTTP concurrency limit reached")
	}
	session := &mcpHTTPSession{
		endpoint: target, admission: admission, limits: mcpHTTPLimitsFor(request.action),
	}
	opCtx, opCancel := context.WithTimeout(ctx, mcpHTTPOperationLimit)
	outcome, err := func() (jsontext.Value, error) {
		initialized, err := session.request(opCtx, 1, "initialize", map[string]any{
			"protocolVersion": mcpProtocolVersion,
			"capabilities":    map[string]any{},
			"clientInfo":      map[string]any{"name": "spore", "version": mcpVersion},
		})
		if err != nil {
			return nil, err
		}
		object, _ := parseObject(initialized)
		version, _ := objectString(object, "protocolVersion")
		if version != mcpProtocolVersion {
			return nil, mcpFailed("unsupported MCP HTTP version")
		}
		if !mcpHTTPCapability(request.action, initialized) {
			return nil, mcpFailed("MCP HTTP server lacks the requested capability")
		}
		session.initialized = true
		if err := session.notify(opCtx, "notifications/initialized", map[string]any{}); err != nil {
			return nil, err
		}
		result, err := mcpHTTPRunAction(opCtx, session, request)
		if err != nil {
			return nil, err
		}
		result, err = mcpNormalize(request.action, result)
		if err != nil {
			return nil, err
		}
		if len(result) > mcpVisibleLimit(request.action) {
			return nil, mcpFailed("MCP visible output exceeds budget; no automatic replay")
		}
		return result, nil
	}()
	opCancel()
	if ctx.Err() != nil {
		outcome, err = nil, sandbox.ErrCancelled
	} else if errors.Is(opCtx.Err(), context.DeadlineExceeded) {
		outcome, err = nil, mcpFailed("MCP HTTP deadline exceeded; effects may be uncertain and will not be replayed")
	}
	session.terminate()
	session.connection.close()
	return outcome, err
}

func mcpHTTPRun(ctx context.Context, endpoint *mcpHTTPApprovedEndpoint, request mcpHTTPRequest) (jsontext.Value, error) {
	return mcpHTTPQuery(ctx, endpoint.url, mcpHTTPPublic, request)
}
