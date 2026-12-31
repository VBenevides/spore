package server

// A bounded local HTTP listener. It has no agent or tool-execution interface.

import (
	"bytes"
	"context"
	"encoding/json/jsontext"
	"io"
	"log"
	"math"
	"net"
	"net/http"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/VBenevides/spore/internal/protocol"
)

// Limits bound one shared listener.
type Limits struct {
	BodyBytes      int
	Connections    int
	RequestTimeout time.Duration
	HeaderTimeout  time.Duration
}

// DefaultLimits are the listener defaults.
func DefaultLimits() Limits {
	return Limits{
		BodyBytes:      1024 * 1024,
		Connections:    16,
		RequestTimeout: 120 * time.Second,
		HeaderTimeout:  10 * time.Second,
	}
}

// LimitsFromConfig takes the body limit from the saved proxy configuration.
func LimitsFromConfig(config protocol.ProxyConfig) Limits {
	limits := DefaultLimits()
	if config.MaxBodyBytes > uint64(math.MaxInt) {
		limits.BodyBytes = math.MaxInt
	} else {
		limits.BodyBytes = int(config.MaxBodyBytes)
	}
	return limits
}

func (l Limits) withDefaults() Limits {
	defaults := DefaultLimits()
	if l.BodyBytes <= 0 {
		l.BodyBytes = defaults.BodyBytes
	}
	if l.Connections <= 0 {
		l.Connections = defaults.Connections
	}
	if l.RequestTimeout <= 0 {
		l.RequestTimeout = defaults.RequestTimeout
	}
	if l.HeaderTimeout <= 0 {
		l.HeaderTimeout = defaults.HeaderTimeout
	}
	return l
}

func proxyErrorBytes(message string) []byte {
	data := mustJSONText(map[string]any{
		"type": "error",
		"error": map[string]any{
			"type": "api_error", "message": message,
		},
	})
	return data
}

func bytesReader(data []byte) io.Reader { return bytes.NewReader(data) }

func proxyRequest(ctx context.Context, request *http.Request, key ProxyKey, handler Handler, limits Limits) *Response {
	headers := request.Header
	if _, origin := headers["Origin"]; origin {
		return errorResponse(http.StatusForbidden, "Browser requests are not allowed")
	}
	if _, site := headers["Sec-Fetch-Site"]; site {
		return errorResponse(http.StatusForbidden, "Browser requests are not allowed")
	}
	candidate, ok := credential(headers)
	if !ok || !key.matches(candidate) {
		return errorResponse(http.StatusUnauthorized, "A proxy API key is required")
	}
	method := request.Method
	if method != http.MethodPost && method != http.MethodGet {
		return errorResponse(http.StatusMethodNotAllowed, "Use GET or POST")
	}
	if _, present := headers["Content-Encoding"]; present {
		return errorResponse(http.StatusUnsupportedMediaType, "Content encoding is not supported")
	}
	path := request.URL.Path
	if request.URL.RawQuery != "" || request.URL.ForceQuery {
		return errorResponse(http.StatusBadRequest, "Query parameters are not supported")
	}
	if method == http.MethodGet {
		_, hasLength := headers["Content-Length"]
		_, hasTransfer := headers["Transfer-Encoding"]
		if hasLength || hasTransfer || request.ContentLength > 0 || len(request.TransferEncoding) > 0 {
			return errorResponse(http.StatusBadRequest, "A GET request must not carry a body")
		}
		return handler(ctx, http.MethodGet, path, jsontext.Value("null"))
	}
	contentType := headers.Get("Content-Type")
	mediaType, _, _ := strings.Cut(contentType, ";")
	if strings.TrimSpace(mediaType) != "application/json" {
		return errorResponse(http.StatusUnsupportedMediaType, "Use application/json")
	}
	data, err := io.ReadAll(io.LimitReader(request.Body, int64(limits.BodyBytes)+1))
	if err != nil || len(data) > limits.BodyBytes {
		return errorResponse(http.StatusRequestEntityTooLarge, "Request body exceeds the size limit")
	}
	if !validJSONText(data) {
		return errorResponse(http.StatusBadRequest, "Request must be a JSON object")
	}
	object, ok := parseJSONObject(data)
	if !ok {
		return errorResponse(http.StatusBadRequest, "Request must be a JSON object")
	}
	value := mustJSONText(object)
	return handler(ctx, http.MethodPost, path, value)
}

// Listener is one bounded loopback HTTP listener.
type Listener struct {
	port     uint16
	server   *http.Server
	tracking *trackedListener
	key      ProxyKey
	handler  Handler
	limits   Limits
	logging  *proxyLogging
	rootCtx  context.Context
	rootStop context.CancelFunc
	done     chan struct{}
	running  atomic.Bool
	stopOnce sync.Once
}

func StartListener(port uint16, key ProxyKey, handler Handler, limits Limits) (*Listener, error) {
	return startListenerLogged(port, key, handler, limits, nil)
}

func startListenerLogged(port uint16, key ProxyKey, handler Handler, limits Limits, logging *proxyLogging) (*Listener, error) {
	limits = limits.withDefaults()
	tcp, err := net.ListenTCP("tcp4", &net.TCPAddr{IP: net.IPv4(127, 0, 0, 1), Port: int(port)})
	if err != nil {
		return nil, err
	}
	actualPort := uint16(tcp.Addr().(*net.TCPAddr).Port)
	rootCtx, rootStop := context.WithCancel(context.Background())
	listener := &Listener{
		port: actualPort, key: key, handler: handler, limits: limits, logging: logging,
		rootCtx: rootCtx, rootStop: rootStop, done: make(chan struct{}),
	}
	listener.tracking = &trackedListener{
		Listener: tcp, max: limits.Connections,
		totalDeadline: limits.RequestTimeout + limits.HeaderTimeout,
	}
	server := &http.Server{
		Handler:           listener,
		ReadHeaderTimeout: limits.HeaderTimeout,
		MaxHeaderBytes:    16 * 1024,
		ErrorLog:          log.New(io.Discard, "", 0),
		BaseContext:       func(net.Listener) context.Context { return rootCtx },
		ConnContext: func(ctx context.Context, connection net.Conn) context.Context {
			if tracked, ok := connection.(*trackedConn); ok {
				return context.WithValue(ctx, trackedConnKey{}, tracked)
			}
			return ctx
		},
	}
	server.SetKeepAlivesEnabled(false)
	listener.server = server
	listener.running.Store(true)
	go func() {
		_ = server.Serve(listener.tracking)
		listener.running.Store(false)
		close(listener.done)
	}()
	return listener, nil
}

type trackedConnKey struct{}

type trackedListener struct {
	net.Listener
	max           int
	totalDeadline time.Duration
	mu            sync.Mutex
	active        int
}

func (l *trackedListener) Accept() (net.Conn, error) {
	connection, err := l.Listener.Accept()
	if err != nil {
		return nil, err
	}
	l.mu.Lock()
	rejected := l.active >= l.max
	if !rejected {
		l.active++
	}
	l.mu.Unlock()
	tracked := &trackedConn{Conn: connection, listener: l, rejected: rejected}
	if rejected {
		_ = connection.SetDeadline(time.Now().Add(50 * time.Millisecond))
	} else {
		_ = connection.SetDeadline(time.Now().Add(l.totalDeadline))
	}
	return tracked, nil
}

type trackedConn struct {
	net.Conn
	listener *trackedListener
	rejected bool
	once     sync.Once
}

func (c *trackedConn) Close() error {
	c.once.Do(func() {
		if !c.rejected {
			c.listener.mu.Lock()
			c.listener.active--
			c.listener.mu.Unlock()
		}
	})
	return c.Conn.Close()
}

func (l *Listener) Port() uint16  { return l.port }
func (l *Listener) Running() bool { return l.running.Load() }
func (l *Listener) Stop() {
	if l == nil {
		return
	}
	l.stopOnce.Do(func() {
		l.rootStop()
		_ = l.server.Close()
		<-l.done
	})
}

func (l *Listener) ServeHTTP(w http.ResponseWriter, request *http.Request) {
	defer func() {
		_ = recover()
	}()
	if tracked, ok := request.Context().Value(trackedConnKey{}).(*trackedConn); ok && tracked.rejected {
		record := telemetryRecordFor(request.Method, request.URL.Path, l.logging)
		response := errorResponse(http.StatusServiceUnavailable, "Proxy concurrency limit reached")
		l.writeResponse(w, request, telemetryWrap(response, record))
		return
	}
	record := telemetryRecordFor(request.Method, request.URL.Path, l.logging)
	requestCtx, cancel := context.WithTimeout(request.Context(), l.limits.RequestTimeout)
	defer cancel()
	result := make(chan *Response, 1)
	go func() {
		var response *Response
		func() {
			defer func() {
				if recover() != nil {
					response = errorResponse(http.StatusInternalServerError, "Internal server error")
				}
			}()
			response = proxyRequest(requestCtx, request, l.key, l.handler, l.limits)
		}()
		result <- response
	}()
	var response *Response
	select {
	case response = <-result:
	case <-requestCtx.Done():
		select {
		case response = <-result:
		default:
			_ = request.Body.Close()
			response = errorResponse(http.StatusGatewayTimeout, "Proxy request timed out")
		}
	}
	response = telemetryWrap(response, record)
	l.writeResponse(w, request, response)
}

func (l *Listener) writeResponse(w http.ResponseWriter, request *http.Request, response *Response) {
	for name, values := range response.header {
		for _, value := range values {
			w.Header().Add(name, value)
		}
	}
	w.WriteHeader(response.status)
	flusher, _ := w.(http.Flusher)
	if flusher != nil {
		flusher.Flush()
	}
	buffer := make([]byte, 32*1024)
	for {
		n, err := response.body.Read(buffer)
		if n > 0 {
			if _, writeErr := w.Write(buffer[:n]); writeErr != nil {
				break
			}
			if flusher != nil {
				flusher.Flush()
			}
		}
		if err != nil {
			break
		}
	}
	_ = response.body.Close()
}
