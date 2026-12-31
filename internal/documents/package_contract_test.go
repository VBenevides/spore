package documents

import (
	"errors"
	"strings"
	"testing"
)

func TestInputAndExpansionBoundariesAllowEquality(t *testing.T) {
	if CheckInputSize(MaxInputBytes) != nil || CheckInputSize(MaxInputBytes+1) != ErrInputBudget {
		t.Error("input boundary changed")
	}
	for _, test := range []struct {
		size, total uint64
		budget      zipBudget
		want        error
	}{
		{MaxMemberBytes, MaxExpandedBytes - MaxMemberBytes, zipLimits, nil},
		{MaxMemberBytes + 1, 0, zipLimits, ErrMemberBudget},
		{1, MaxExpandedBytes, zipLimits, ErrExpansionBudget},
		{1, ^uint64(0), zipBudget{1, ^uint64(0), ^uint64(0)}, ErrExpansionBudget},
		{0, MaxExpandedBytes + 1, zipLimits, ErrExpansionBudget},
	} {
		if got := checkExpansion(test.size, test.total, test.budget); !errors.Is(got, test.want) {
			t.Error(test.size, test.total, got, test.want)
		}
	}
}

func TestPackageRoutingDoesNotTrustNamesOrAmbiguousContainers(t *testing.T) {
	for _, extension := range []string{"PDF", "docx", "xls", "xlsx", "xlsm", "xlsb", "xla", "xlam", "ods"} {
		if !LooksLikeDocument([]byte("plain"), "a."+extension) {
			t.Error("lost extension hint", extension)
		}
		if _, err := Detect([]byte("plain")); !errors.Is(err, ErrInvalidPackage) {
			t.Error("extension routing must not validate bytes", extension, err)
		}
	}
	if !LooksLikeDocument([]byte("%PDF-1.7"), "a.txt") || LooksLikeDocument([]byte("hello"), "a.txt") {
		t.Error("wrong content hint")
	}
	for _, data := range [][]byte{
		[]byte("PK\x03\x04garbage"),
		zipOf(t, [2]string{"word/document.xml", "<document/>"}, [2]string{"xl/workbook.xml", "<workbook/>"}),
		zipOf(t, [2]string{"word/document.xml", "<document/>"}),
		zipOf(t, [2]string{"[Content_Types].xml", "<Types/>"}, [2]string{"_rels/.rels", "<Relationships/>"},
			[2]string{"word/document.xml", "<document/>"}, [2]string{"xl/workbook.xml", "<workbook/>"}),
	} {
		if _, err := Detect(data); !errors.Is(err, ErrInvalidPackage) {
			t.Error("ambiguous, corrupt, or incomplete package accepted", err)
		}
	}
}

func TestPackageRelationshipsStayInert(t *testing.T) {
	const relationships = "<Relationships><Relationship Target='file:///private' TargetMode='External'/><Relationship Target='https://127.0.0.1:1' TargetMode='External'/></Relationships>"
	members, err := openPackage(zipOf(t, [2]string{"_rels/.rels", relationships}), zipLimits)
	if err != nil || len(members) != 1 || string(members["_rels/.rels"]) != relationships {
		t.Error("external targets changed the package", members, err)
	}
	if MaxMembers != 10000 {
		t.Error("member limit changed", MaxMembers)
	}
}

func TestSpreadsheetCoordinatesAndPublicValueDisplay(t *testing.T) {
	for position, want := range map[position]string{{0, 0}: "A1", {1, 26}: "AA2", {1048575, 16383}: "XFD1048576"} {
		if got := coordinate(position); got != want {
			t.Error(position, got, want)
		}
	}
	// Table rendering bypasses the legacy typed helper for primitive values.
	for _, test := range []struct {
		value cellValue
		want  string
	}{
		{cellValue{kind: cellInt, integer: -2}, "-2"},
		{cellValue{kind: cellFloat, number: 1.25}, "1.25"},
		{cellValue{kind: cellBool, flag: true}, "true"},
		{cellValue{kind: cellError, text: "#DIV/0!"}, "#DIV/0!"},
		{cellValue{kind: cellString, text: "é\t\n|`"}, "é\t\n|`"},
		{cellValue{kind: cellDateTimeISO, text: "2026-01-02"}, `datetime: "2026-01-02"`},
	} {
		if got := test.value.display(); got != test.want {
			t.Error(test.value, got, test.want)
		}
	}
	for _, epoch1904 := range []bool{false, true} {
		want := "1900-01-01"
		if epoch1904 {
			want = "1904-01-02"
		}
		if got := (cellValue{kind: cellDateTime, number: 1, date1904: epoch1904}).display(); !strings.Contains(got, want) {
			t.Error(epoch1904, got, want)
		}
	}
	if got := strings.Join(chunks("é\t\n|`"), ""); got != "é&#9;<br>&#124;&#96;" {
		t.Error("table escaping lost Unicode or structure", got)
	}
}
