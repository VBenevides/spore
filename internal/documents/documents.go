// Package documents reads documents without changing them. Parsers run in a
// supervised worker process, never in the host tool process.
package documents

import (
	"path/filepath"
	"slices"
	"strings"
)

// Limits of one document read.
const (
	MaxInputBytes    = 64 << 20
	MaxExpandedBytes = 256 << 20
	MaxMemberBytes   = 32 << 20
	MaxMembers       = 10_000
	WorkerSeconds    = 30
	MaxWorkers       = 2
)

// Error is a stable diagnostic. It never holds parser messages or content.
type Error string

// Error returns the message.
func (e Error) Error() string { return errorText[e] }

// The named errors. The value is the wire name.
const (
	ErrInputBudget        Error = "InputBudget"
	ErrExpansionBudget    Error = "ExpansionBudget"
	ErrMemberBudget       Error = "MemberBudget"
	ErrMemberCount        Error = "MemberCount"
	ErrInvalidPackage     Error = "InvalidPackage"
	ErrInvalidXML         Error = "InvalidXml"
	ErrInvalidRange       Error = "InvalidRange"
	ErrInvalidPDF         Error = "InvalidPdf"
	ErrInvalidSpreadsheet Error = "InvalidSpreadsheet"
	ErrInvalidDocx        Error = "InvalidDocx"
	ErrParserUnavailable  Error = "ParserUnavailable"
	ErrWorkerFailed       Error = "WorkerFailed"
	ErrDeadline           Error = "Deadline"
	ErrCancelled          Error = "Cancelled"
	ErrWorkerUnavailable  Error = "WorkerUnavailable"
	ErrOutputBudget       Error = "OutputBudget"
)

var errorText = map[Error]string{
	ErrInputBudget:        "document input exceeds 64 MiB",
	ErrExpansionBudget:    "document expanded data exceeds 256 MiB",
	ErrMemberBudget:       "document ZIP member exceeds 32 MiB",
	ErrMemberCount:        "document ZIP member count exceeds 10000",
	ErrInvalidPackage:     "document package is invalid, encrypted, ambiguous, or unsupported",
	ErrInvalidXML:         "document XML is invalid or contains a forbidden DTD or entity",
	ErrInvalidRange:       "offset must be positive; limit must be 1..2000",
	ErrInvalidPDF:         "PDF is encrypted, malformed, or unsupported",
	ErrInvalidSpreadsheet: "spreadsheet is encrypted, malformed, or unsupported",
	ErrInvalidDocx:        "DOCX has invalid or missing textual parts or relationships",
	ErrParserUnavailable:  "document parser is not available for this format",
	ErrWorkerFailed:       "document parser failed or exceeded its memory budget",
	ErrDeadline:           "document parser exceeded its 30-second deadline",
	ErrCancelled:          "document read was cancelled",
	ErrWorkerUnavailable:  "document worker is unavailable",
	ErrOutputBudget:       "document worker output exceeds its budget",
}

// Format is a detected document family.
type Format string

// The formats.
const (
	PDF  Format = "PDF"
	DOCX Format = "DOCX"
	XLSX Format = "XLSX-family"
	XLSB Format = "XLSB"
	XLS  Format = "XLS-family"
	ODS  Format = "ODS"
)

// formatExtensions lists the file name extensions of each format.
var formatExtensions = map[Format][]string{
	PDF: {"pdf"}, DOCX: {"docx"}, XLSX: {"xlsx", "xlsm", "xlam"},
	XLS: {"xls", "xla"}, XLSB: {"xlsb"}, ODS: {"ods"},
}

func extension(path string) string {
	name := filepath.Base(path)
	// A name such as ".pdf" has no extension.
	if i := strings.LastIndexByte(name, '.'); i > 0 {
		return strings.ToLower(name[i+1:])
	}
	return ""
}

// DocumentExtension reports a document file name.
func DocumentExtension(path string) bool {
	ext := extension(path)
	for _, list := range formatExtensions {
		if slices.Contains(list, ext) {
			return true
		}
	}
	return false
}

const compoundMagic = "\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1"

// LooksLikeDocument is a routing hint only. The worker validates the content.
func LooksLikeDocument(data []byte, path string) bool {
	start := string(data[:min(len(data), 8)])
	return DocumentExtension(path) || strings.HasPrefix(start, "%PDF-") ||
		strings.HasPrefix(start, "PK\x03\x04") || start == compoundMagic
}

// CheckInputSize refuses an oversized source before it is read.
func CheckInputSize(size int64) error {
	if size > MaxInputBytes {
		return ErrInputBudget
	}
	return nil
}
