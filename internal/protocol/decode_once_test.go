package protocol

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"reflect"
	"strings"
	"testing"
	"time"
)

// validateFirst is Decode as it was before: a validity check, then the shape
// check, then the reading.
func validateFirst(data []byte, out any) error {
	if !jsontext.Value(data).IsValid() {
		return errors.New("invalid JSON")
	}
	if legacy := checkShape(reflect.TypeOf(out).Elem(), data); legacy != nil {
		return legacy
	}
	return json.Unmarshal(data, out)
}

type decodeNested struct {
	ID    uint64                  `json:"id"`
	List  [][]string              `json:"list" wire:"default"`
	Ref   *decodeNested           `json:"ref"`
	Byte  []byte                  `json:"byte" wire:"default"`
	Any   any                     `json:"any" wire:"default"`
	Entry jsontext.Value          `json:"entry" wire:"default"`
	Own   *streamOwnedValue       `json:"own"`
	Map   map[string]decodeNested `json:"map" wire:"default"`
}

var decodeTargets = []func() any{
	func() any { return &streamShapeFixture{Name: "before"} },
	func() any { return &decodeNested{ID: 7} },
	func() any { return &map[string]jsontext.Value{} },
	func() any { return &[]streamShapeChild{} },
	func() any { return new(any) },
	func() any { return new(int) },
	func() any { return new(*string) },
	func() any { return new(jsontext.Value) },
	func() any { return &streamOwnedValue{} },
}

// compareDecode requires the same result, error text and output value.
func compareDecode(t testing.TB, data []byte) {
	t.Helper()
	for _, target := range decodeTargets {
		want, got := target(), target()
		wantErr := validateFirst(data, want)
		gotErr := Decode(data, got)
		if (gotErr == nil) != (wantErr == nil) {
			t.Fatalf("%T %q: got %v want %v", got, data, gotErr, wantErr)
		}
		if gotErr != nil && !oldError(data, target, gotErr.Error()) {
			t.Fatalf("%T %q: got %v want %v", got, data, gotErr, wantErr)
		}
		if (gotErr == nil || wantErr.Error() == "invalid JSON") && !reflect.DeepEqual(got, want) {
			t.Fatalf("%T %q: value %#v want %#v", got, data, got, want)
		}
	}
}

// oldError reports whether the old code can give message. It reads map members
// in random order, so one input can have several errors.
func oldError(data []byte, target func() any, message string) bool {
	for range 1000 {
		if err := validateFirst(data, target()); err != nil && err.Error() == message {
			return true
		}
	}
	return false
}

// within fails when work does not return, such as a decoder that loops.
func within(t *testing.T, work func()) {
	t.Helper()
	done := make(chan struct{})
	go func() { defer close(done); work() }()
	select {
	case <-done:
	case <-time.After(30 * time.Second):
		t.Fatal("Decode did not return")
	}
}

var validDocuments = []string{
	`{"name":"ok","items":[{"value":"v","count":1}],"labels":{"a":{"value":"b"}},"raw":[{}],"owned":{"x":1}}`,
	`{"id":1,"list":[["a"],[]],"ref":{"id":2},"byte":"aGk=","any":[1,{"a":null}],"entry":{"k":[]},"own":1,"map":{"m":{"id":3}}}`,
	`[{"value":"v"}]`, `{"a":{"b":[1,2]}}`, `"text"`, `12`, `null`, `true`, `[]`, `{}`,
}

// E1: empty input.
func TestDecodeEmptyInput(t *testing.T) {
	for _, data := range []string{"", " ", "\n\t "} {
		var out streamShapeFixture
		if err := Decode([]byte(data), &out); err == nil || err.Error() != "invalid JSON" {
			t.Fatalf("%q: %v", data, err)
		}
		compareDecode(t, []byte(data))
	}
}

// E2: each truncation of a document returns an error in limited time.
func TestDecodeTruncatedInput(t *testing.T) {
	within(t, func() {
		for _, document := range validDocuments {
			for length := range len(document) {
				compareDecode(t, []byte(document[:length]))
			}
		}
	})
}

// E3: data after the value is rejected.
func TestDecodeTrailingData(t *testing.T) {
	for _, document := range validDocuments {
		for _, tail := range []string{" null", "{}", "x", ",", "]", "}", " 1", "\x00", "\"", " \n"} {
			compareDecode(t, []byte(document+tail))
		}
	}
}

// E4: invalid input does not change the output.
func TestDecodeInvalidInputKeepsTheOutput(t *testing.T) {
	within(t, func() {
		for _, data := range []string{
			`{"name":"x","items":[],}`, `{"name":"x" "items":[]}`, `{"name":"x","items":[,]}`,
			`{"name":"x","items":[{"value":tru}]}`, `{"name":"x",items:[]}`, `{"name":"x","items":[1 2]}`,
			`{"name":"x","items":{"a"}}`, `{"name":"x","items":[],"raw":{"a":}}`, `{"name":"x","items":[],"labels":{"a" 1}}`,
			`[1,]`, `{,}`, `{"name"}`, `01`, `+1`, `'a'`, `{"name":"x","items":[]]`,
		} {
			out := streamShapeFixture{Name: "before"}
			if err := Decode([]byte(data), &out); err == nil || out.Name != "before" {
				t.Fatalf("%q: %v %q", data, err, out.Name)
			}
			compareDecode(t, []byte(data))
		}
	})
}

// E5: duplicate names and invalid UTF-8 at each depth.
func TestDecodeDuplicateNamesAndUTF8(t *testing.T) {
	for _, data := range []string{
		`{"name":"a","name":"b","items":[]}`, `{"name":"a","items":[],"raw":{"k":1,"k":2}}`,
		`{"name":"a","items":[],"future":{"k":1,"k":2}}`, `{"name":"a","items":[],"owned":{"k":1,"k":2}}`,
		"{\"name\":\"\xff\",\"items\":[]}", "{\"name\":\"a\",\"items\":[],\"raw\":[\"\xc0\"]}",
		"{\"name\":\"a\",\"items\":[],\"future\":\"\xff\"}", "{\"\xff\":1,\"name\":\"a\",\"items\":[]}",
		`{"name":"\ud800","items":[]}`, `{"name":"a","items":[],"labels":{"k":{"value":"v"},"k":{"value":"w"}}}`,
	} {
		compareDecode(t, []byte(data))
	}
}

// E6: deep and large input.
func TestDecodeDeepAndLargeInput(t *testing.T) {
	within(t, func() {
		for _, depth := range []int{100, 9999, 10000, 10001, 20000} {
			open, closed := strings.Repeat("[", depth), strings.Repeat("]", depth)
			compareDecode(t, []byte(open+closed))
			compareDecode(t, []byte(`{"name":"a","items":[],"raw":`+open+closed+`}`))
			compareDecode(t, []byte(open))
		}
		large := `{"name":"` + strings.Repeat("a", 4<<20) + `","items":[]}`
		compareDecode(t, []byte(large))
		compareDecode(t, []byte(large[:len(large)-1]))
	})
}

// E7: own decoders and raw members.
func TestDecodeOwnDecoderAndRawMembers(t *testing.T) {
	for _, data := range []string{
		`{"name":"a","items":[],"raw":{"x":[1]},"owned":[{"y":2}]}`, `{"name":"a","items":[],"owned":{`,
		`{"name":"a","items":[],"raw":{`, `{"id":1,"ref":null,"own":{"q":1},"entry":null}`, `{"id":1,"own":"s","ref":null}`,
	} {
		compareDecode(t, []byte(data))
	}
}

func FuzzDecodeMatchesValidateFirst(f *testing.F) {
	for _, data := range validDocuments {
		f.Add([]byte(data))
	}
	f.Add([]byte(`{"name":"ok","items":[`))
	f.Fuzz(func(t *testing.T, data []byte) { compareDecode(t, data) })
}
