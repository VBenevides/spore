package sandbox

import (
	"container/list"
	"strings"
	"testing"
	"time"
)

func TestContentCacheDropsChangedExpiredAndOldEntries(t *testing.T) {
	cache := &contentCache{entries: map[string]*list.Element{}, order: list.New()}
	now := time.Now()
	stamp := contentStamp{size: 1}
	cache.put("a", "x", stamp, now)
	if text, ok := cache.get("a", stamp, now); !ok || text != "x" {
		t.Fatal("missing entry")
	}
	if _, ok := cache.get("a", contentStamp{size: 2}, now); ok || cache.bytes != 0 {
		t.Fatal("a changed file was served")
	}
	cache.put("a", "x", stamp, now)
	if _, ok := cache.get("a", stamp, now.Add(cacheTTL+time.Second)); ok {
		t.Fatal("an expired entry was served")
	}
	big := strings.Repeat("y", cacheFileLimit)
	for i := range cacheByteLimit/cacheFileLimit + 1 {
		cache.put(strings.Repeat("p", i+1), big, stamp, now)
	}
	if _, ok := cache.get("p", stamp, now); ok || cache.bytes > cacheByteLimit {
		t.Fatal("the byte limit was passed", cache.bytes)
	}
}
