// A bounded in-memory cache of the text of searched files.

package sandbox

import (
	"container/list"
	"io/fs"
	"sync"
	"syscall"
	"time"
)

const (
	cacheFileLimit  = 512 * 1024
	cacheByteLimit  = 64 * 1024 * 1024
	cacheEntryLimit = 4096
	cacheTTL        = 10 * time.Minute
)

// contentStamp changes with every rewrite: ctime cannot be set by a program.
type contentStamp struct {
	modified, changed syscall.Timespec
	size              int64
}

func contentStampOf(info fs.FileInfo) (contentStamp, bool) {
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok {
		return contentStamp{}, false
	}
	return contentStamp{stat.Mtim, stat.Ctim, stat.Size}, true
}

type cachedContent struct {
	path, text string
	stamp      contentStamp
	inserted   time.Time
}

type contentCache struct {
	mu      sync.Mutex
	entries map[string]*list.Element
	order   *list.List // most recently used first
	bytes   int
}

var searchContent = &contentCache{entries: map[string]*list.Element{}, order: list.New()}

func (c *contentCache) get(path string, stamp contentStamp, now time.Time) (string, bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	element := c.entries[path]
	if element == nil {
		return "", false
	}
	entry := element.Value.(*cachedContent)
	if entry.stamp != stamp || now.Sub(entry.inserted) > cacheTTL {
		c.remove(element)
		return "", false
	}
	c.order.MoveToFront(element)
	return entry.text, true
}

func (c *contentCache) put(path, text string, stamp contentStamp, now time.Time) {
	if len(text) > cacheFileLimit {
		return
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	if element := c.entries[path]; element != nil {
		c.remove(element)
	}
	c.entries[path] = c.order.PushFront(&cachedContent{path, text, stamp, now})
	c.bytes += len(text)
	for c.bytes > cacheByteLimit || c.order.Len() > cacheEntryLimit {
		c.remove(c.order.Back())
	}
}

func (c *contentCache) remove(element *list.Element) {
	entry := c.order.Remove(element).(*cachedContent)
	delete(c.entries, entry.path)
	c.bytes -= len(entry.text)
}
