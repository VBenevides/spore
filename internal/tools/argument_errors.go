package tools

import (
	"fmt"
	"strings"

	"github.com/VBenevides/spore/internal/sandbox"
)

func coreArgumentError(name string, err error) error {
	var hint string
	switch name {
	case "read":
		hint = `Required: string path. Optional: positive whole-number offset and limit (lines). Example (shape only): {"path":"file","offset":1,"limit":100}`
	case "write":
		hint = `Required: string path and content. Empty content is valid. Example (shape only): {"path":"file","content":""}`
	case "edit":
		hint = `Required: string path and non-empty edits array with string oldText and newText. Empty newText is valid. Example (shape only): {"path":"file","edits":[{"oldText":"old","newText":"new"}]}`
	case "bash":
		hint = `Required: non-empty string command. Optional: positive whole-number timeout (seconds) OR timeout_ms (milliseconds). Example (shape only): {"command":"true","timeout":30}`
	default:
		return err
	}
	detail := err.Error()
	if e, ok := err.(*sandbox.Error); ok {
		detail = e.Message
	}
	// Argument errors never include supplied values. Bound diagnostics even when
	// a parser reports a large field name or input shape.
	if len(detail) > 768 {
		detail = "invalid arguments; check field names, types, and limits"
	}
	return denied(name + ": " + detail + ". " + hint)
}

func validateCoreArguments(name string, m jmap) error {
	switch name {
	case "read":
		if _, ok := m["files"]; ok {
			return nil
		}
		return readProperties(m)
	case "write":
		if err := rejectUnknown(m, "path", "content"); err != nil {
			return err
		}
		if _, err := requireStringField(m, "path"); err != nil {
			return err
		}
		_, err := requireStringField(m, "content")
		return err
	case "bash":
		if err := rejectUnknown(m, "command", "timeout_ms", "reduce_output"); err != nil {
			return err
		}
		command, err := requireStringField(m, "command")
		if err != nil {
			return err
		}
		timeout := uint64(sandbox.DefaultShellTimeoutMS)
		if value, ok := m["timeout_ms"]; ok {
			if n, valid := jsonAsInt64(value); valid && n < 0 {
				return denied(fmt.Sprintf("shell timeout_ms must be between 1 and %d", sandbox.MaxShellTimeoutMS))
			}
			timeout, err = requireUintField(m, "timeout_ms")
			if err != nil {
				return err
			}
			if timeout == 0 {
				return denied(fmt.Sprintf("shell timeout_ms must be between 1 and %d", sandbox.MaxShellTimeoutMS))
			}
		}
		if _, err := optionalBoolField(m, "reduce_output", true); err != nil {
			return err
		}
		return validateShellRequest(command, timeout)
	case "edit":
		if raw, ok := m["files"]; ok {
			if len(m) != 1 {
				return denied("files cannot be combined with single-file arguments")
			}
			files, ok := jsonParseArray(raw)
			if !ok || len(files) == 0 || len(files) > 16 {
				return denied("files must contain between 1 and 16 entries")
			}
			for i, raw := range files {
				file, ok := jsonParseObject(raw)
				if !ok {
					return denied(fmt.Sprintf("files[%d] must be an object", i))
				}
				if err := validateSingleEdit(file); err != nil {
					return denied(fmt.Sprintf("files[%d]: %s", i, err))
				}
			}
			return nil
		}
		return validateSingleEdit(m)
	}
	return nil
}

func validateSingleEdit(m jmap) error {
	if _, ok := m["path"]; !ok {
		return denied("edit requires a string path; use \"path\" for the file name")
	}
	if _, err := requireStringField(m, "path"); err != nil {
		return err
	}
	batch, err := validateEditArguments(m)
	if err != nil {
		return err
	}
	if !batch {
		for _, field := range []string{"old_text", "new_text"} {
			if _, err := requireStringField(m, field); err != nil {
				return err
			}
		}
	}
	return nil
}

// Keep unknown user-controlled keys out of diagnostic output.
func unknownArgument(context string) error {
	return schemaError(strings.TrimSpace(context + " unknown field; remove unsupported keys"))
}
