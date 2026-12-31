// Package skills holds the skill text that ships inside the binaries.
package skills

import "embed"

// Files holds each bundled skill and its references.
//
//go:embed */SKILL.md */references/*
var Files embed.FS
