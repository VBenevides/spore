//go:build unix

package tui

import (
	"errors"
	"fmt"
	"os"
	"strconv"
	"syscall"
)

const keyTraceBytes = 1 << 20

// traceKey appends one unmasked key to the file of SPORE_KEY_TRACE. The trace
// is optional, so any doubt about the file drops the record.
func traceKey(key Key) {
	if path := os.Getenv("SPORE_KEY_TRACE"); path != "" {
		_ = traceKeyTo(path, key)
	}
}

func traceKeyTo(path string, key Key) (result error) {
	file, err := os.OpenFile(path, os.O_CREATE|os.O_APPEND|os.O_WRONLY|syscall.O_NOFOLLOW|syscall.O_NONBLOCK, 0o600)
	if err != nil {
		return err
	}
	defer func() { result = errors.Join(result, file.Close()) }()
	info, err := file.Stat()
	if err != nil {
		return err
	}
	stat, ok := info.Sys().(*syscall.Stat_t)
	if !ok || !info.Mode().IsRegular() || info.Mode().Perm()&0o077 != 0 ||
		int(stat.Uid) != os.Geteuid() || stat.Nlink != 1 {
		return errors.New("unsafe key trace file")
	}
	// Closing the file releases the lock.
	if err := syscall.Flock(int(file.Fd()), syscall.LOCK_EX|syscall.LOCK_NB); err != nil {
		return err
	}
	code := fmt.Sprintf("code=%d", key.Code)
	if key.Code == KeyChar {
		code = strconv.QuoteRune(key.Rune)
	}
	record := fmt.Sprintf("%s mods=%d\n", code, key.Mods)
	if info, err = file.Stat(); err != nil || info.Size()+int64(len(record)) > keyTraceBytes {
		return errors.New("key trace size limit reached")
	}
	_, err = file.WriteString(record)
	return err
}
