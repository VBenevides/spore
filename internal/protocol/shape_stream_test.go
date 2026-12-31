package protocol

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"fmt"
	"reflect"
	"strings"
	"sync"
	"testing"
)

type streamShapeChild struct {
	Closed
	Value string `json:"value"`
	Count uint64 `json:"count" wire:"default"`
}

type streamOwnedValue struct{ text string }

func (v *streamOwnedValue) UnmarshalJSON(data []byte) error { v.text = string(data); return nil }

type streamShapeFixture struct {
	Closed
	Name     string                      `json:"name"`
	Items    []streamShapeChild          `json:"items"`
	Labels   map[string]streamShapeChild `json:"labels" wire:"default"`
	Raw      jsontext.Value              `json:"raw" wire:"default"`
	Optional *string                     `json:"optional"`
	Counter  uint64                      `json:"counter" wire:"default"`
	Owned    streamOwnedValue            `json:"owned" wire:"default"`
}

func compareStreamShape(t testing.TB, data []byte) {
	t.Helper()
	if !jsontext.Value(data).IsValid() {
		return
	}
	var want, got streamShapeFixture
	old := checkShape(reflect.TypeFor[streamShapeFixture](), data)
	stream := checkShapeStream(reflect.TypeFor[streamShapeFixture](), jsontext.NewDecoder(bytes.NewBuffer(data)))
	if (stream == nil) != (old == nil) {
		t.Fatalf("shape acceptance changed: stream=%v legacy=%v data=%s", stream, old, data)
	}
	if old == nil {
		old = json.Unmarshal(data, &want)
	}
	err := Decode(data, &got)
	if (err == nil) != (old == nil) {
		t.Fatalf("stream=%v legacy=%v data=%s", err, old, data)
	}
	if err == nil {
		if !reflect.DeepEqual(got, want) {
			t.Fatalf("stream=%#v legacy=%#v", got, want)
		}
	} else if !strings.Contains(err.Error(), "unknown field") && !strings.Contains(old.Error(), "unknown field") && err.Error() != old.Error() {
		t.Fatalf("error changed: stream=%v legacy=%v", err, old)
	}
}

func TestStreamingShapePreservesWireRules(t *testing.T) {
	for name, data := range map[string]string{
		"defaults":                `{"name":"ok","items":[]}`,
		"pointer null":            `{"name":"ok","items":[],"optional":null}`,
		"pointer present":         `{"name":"ok","items":[],"optional":"yes"}`,
		"required missing":        `{"items":[]}`,
		"default null":            `{"name":"ok","items":[],"counter":null}`,
		"required null":           `{"name":null,"items":[]}`,
		"case mismatch":           `{"Name":"ok","items":[]}`,
		"nested missing":          `{"name":"ok","items":[{}]}`,
		"nested valid":            `{"name":"ok","items":[{"value":"界","count":18446744073709551615}]}`,
		"large integer overflow":  `{"name":"ok","items":[],"counter":18446744073709551616}`,
		"map valid":               `{"name":"ok","items":[],"labels":{"k":{"value":"v"}}}`,
		"map invalid":             `{"name":"ok","items":[],"labels":{"k":null}}`,
		"raw null":                `{"name":"ok","items":[],"raw":null}`,
		"raw tree":                `{"name":"ok","items":[],"raw":{"nested":[1,true,null,"界"]}}`,
		"owned object":            `{"name":"ok","items":[],"owned":{"arbitrary":1}}`,
		"owned scalar":            `{"name":"ok","items":[],"owned":7}`,
		"owned null":              `{"name":"ok","items":[],"owned":null}`,
		"unknown empty name":      `{"name":"ok","items":[],"":1}`,
		"unknown field":           `{"name":"ok","items":[],"future":1}`,
		"declaration error order": `{"items":[{}]}`,
		"container mismatch":      `{"name":"ok","items":{}}`,
		"map mismatch":            `{"name":"ok","items":[],"labels":[]}`,
		"top-level mismatch":      `[]`,
	} {
		t.Run(name, func(t *testing.T) { compareStreamShape(t, []byte(data)) })
	}
}

func TestStreamingShapeRejectsSyntaxBeforeChangingOutput(t *testing.T) {
	for _, data := range []string{`{"name":"changed","items":[`, `{"name":"first","name":"second","items":[]}`, `{"name":"changed","items":[]} null`} {
		got := streamShapeFixture{Name: "original"}
		if err := Decode([]byte(data), &got); err == nil || got.Name != "original" {
			t.Fatal("invalid input changed output", err, got.Name)
		}
	}
}

func TestStreamingShapeConcurrentSchemaInitialization(t *testing.T) {
	var workers sync.WaitGroup
	for range 16 {
		workers.Go(func() {
			for range 100 {
				compareStreamShape(t, []byte(`{"name":"ok","items":[{"value":"v"}]}`))
			}
		})
	}
	workers.Wait()
}

func TestStreamingShapeCacheHasFixedBound(t *testing.T) {
	for index := range shapeSchemaLimit + 20 {
		typ := reflect.StructOf([]reflect.StructField{{Name: "Value", Type: reflect.TypeFor[int](), Tag: reflect.StructTag(fmt.Sprintf(`json:"value" fixture:"%d"`, index))}})
		schema := schemaFor(typ)
		if len(schema.fields) != 1 {
			t.Fatal("schema missing fields")
		}
	}
	shapeSchemas.RLock()
	count := len(shapeSchemas.values)
	shapeSchemas.RUnlock()
	if count > shapeSchemaLimit {
		t.Fatal("schema cache exceeds limit", count)
	}
}

func TestStreamingShapeLargeStructAndEmbeddedFields(t *testing.T) {
	fields := make([]reflect.StructField, 70)
	members := make(map[string]int)
	for index := range fields {
		name := fmt.Sprintf("Field%d", index)
		fields[index] = reflect.StructField{Name: name, Type: reflect.TypeFor[int](), Tag: reflect.StructTag(fmt.Sprintf(`json:"%s"`, name))}
		members[name] = index
	}
	typ := reflect.StructOf(fields)
	data, err := json.Marshal(members)
	if err != nil {
		t.Fatal(err)
	}
	if err := Decode(data, reflect.New(typ).Interface()); err != nil {
		t.Fatal(err)
	}
	delete(members, "Field69")
	data, err = json.Marshal(members)
	if err != nil {
		t.Fatal(err)
	}
	if err := Decode(data, reflect.New(typ).Interface()); err == nil || err.Error() != `missing field "Field69"` {
		t.Fatal(err)
	}
	type embedded struct {
		streamShapeChild
		Name string `json:"name"`
	}
	var out embedded
	if err := Decode([]byte(`{"value":"v","name":"n"}`), &out); err != nil {
		t.Fatal(err)
	}
}

func TestStreamingShapeLargeArrayPreservesValues(t *testing.T) {
	data := []byte(`{"name":"large","items":[` + strings.TrimSuffix(strings.Repeat(`{"value":"界","count":7},`, 1000), ",") + `]}`)
	compareStreamShape(t, data)
	var out streamShapeFixture
	if err := Decode(data, &out); err != nil {
		t.Fatal(err)
	}
	if len(out.Items) != 1000 || out.Items[999].Value != "界" || out.Items[999].Count != 7 {
		t.Fatal("large array changed")
	}
}

func FuzzStreamingShapeMatchesLegacyRules(f *testing.F) {
	for _, data := range []string{`{"name":"ok","items":[]}`, `{"name":"ok","items":[{"value":"界"}]}`, `{"items":[null],"name":""}`} {
		f.Add([]byte(data))
	}
	f.Fuzz(func(t *testing.T, data []byte) { compareStreamShape(t, data) })
}

func BenchmarkDecodeStreamingShape(b *testing.B) {
	data := []byte(`{"name":"` + strings.Repeat("payload ", 4000) + `","items":[{"value":"tool"}],"raw":{"provider":[1,2,3]}}`)
	b.ReportAllocs()
	b.SetBytes(int64(len(data)))
	for b.Loop() {
		var out streamShapeFixture
		if err := Decode(data, &out); err != nil {
			b.Fatal(err)
		}
	}
}
