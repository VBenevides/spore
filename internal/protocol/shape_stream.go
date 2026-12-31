package protocol

import (
	"bytes"
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"reflect"
	"strings"
	"sync"
)

type shapeField struct {
	name     string
	kind     reflect.Type
	optional bool
}
type shapeSchema struct {
	fields            []shapeField
	names             map[string]int
	closed, ambiguous bool
}

type shapeReader struct {
	buffer  bytes.Buffer
	decoder *jsontext.Decoder
}

var shapeReaders = sync.Pool{New: func() any {
	reader := new(shapeReader)
	reader.decoder = jsontext.NewDecoder(&reader.buffer)
	return reader
}}

func acquireShapeReader(data []byte) *shapeReader {
	reader := shapeReaders.Get().(*shapeReader)
	reader.buffer = *bytes.NewBuffer(data)
	reader.decoder.Reset(&reader.buffer)
	return reader
}

func releaseShapeReader(reader *shapeReader) {
	reader.buffer = bytes.Buffer{}
	reader.decoder.Reset(&reader.buffer)
	shapeReaders.Put(reader)
}

const shapeSchemaLimit = 512

var shapeSchemas = struct {
	sync.RWMutex
	values map[reflect.Type]*shapeSchema
}{values: make(map[reflect.Type]*shapeSchema)}
var unmarshalKind = reflect.TypeFor[json.Unmarshaler]()

func schemaFor(t reflect.Type) *shapeSchema {
	shapeSchemas.RLock()
	schema := shapeSchemas.values[t]
	shapeSchemas.RUnlock()
	if schema != nil {
		return schema
	}
	schema = &shapeSchema{names: make(map[string]int), closed: t.Implements(closedKind)}
	var collect func(reflect.Type)
	collect = func(t reflect.Type) {
		for i := range t.NumField() {
			field := t.Field(i)
			name, options, _ := strings.Cut(field.Tag.Get("json"), ",")
			if strings.Contains(options, "embed") {
				schema.closed = false
				continue
			}
			if field.Anonymous && name == "" {
				collect(field.Type)
				continue
			}
			if !field.IsExported() || name == "-" {
				continue
			}
			if _, exists := schema.names[name]; exists {
				schema.ambiguous = true
			}
			schema.names[name] = len(schema.fields)
			schema.fields = append(schema.fields, shapeField{name, field.Type, field.Type.Kind() == reflect.Pointer || field.Tag.Get("wire") == "default"})
		}
	}
	collect(t)
	shapeSchemas.Lock()
	defer shapeSchemas.Unlock()
	if old := shapeSchemas.values[t]; old != nil {
		return old
	}
	if len(shapeSchemas.values) < shapeSchemaLimit {
		shapeSchemas.values[t] = schema
	}
	return schema
}

// checkShapeStream consumes one complete value without raw-value maps or slices.
// Input can be invalid: the function then returns an error.
func checkShapeStream(t reflect.Type, decoder *jsontext.Decoder) error {
	if t == rawType {
		return decoder.SkipValue()
	}
	if t.Kind() == reflect.Pointer {
		if decoder.PeekKind() == 'n' {
			return decoder.SkipValue()
		}
		return checkShapeStream(t.Elem(), decoder)
	}
	if decoder.PeekKind() == 'n' {
		if err := decoder.SkipValue(); err != nil {
			return err
		}
		return errors.New("unexpected null")
	}
	if reflect.PointerTo(t).Implements(unmarshalKind) {
		return decoder.SkipValue()
	}
	expected := byte(0)
	switch t.Kind() {
	case reflect.Struct, reflect.Map:
		expected = '{'
	case reflect.Slice:
		expected = '['
	}
	if expected == 0 {
		return decoder.SkipValue()
	}
	// Keep the established semantic error on a container-type mismatch.
	if byte(decoder.PeekKind()) != expected {
		value, err := decoder.ReadValue()
		if err != nil {
			return err
		}
		return checkShape(t, value)
	}
	if t.Kind() == reflect.Struct {
		schema := schemaFor(t)
		if schema.ambiguous {
			value, err := decoder.ReadValue()
			if err != nil {
				return err
			}
			return checkShape(t, value)
		}
		return checkStructStream(schema, decoder)
	}
	if _, err := decoder.ReadToken(); err != nil {
		return err
	}
	var first error
	end := jsontext.Kind(']')
	if expected == '{' {
		end = '}'
	}
	for decoder.PeekKind() != end {
		if expected == '{' {
			if _, err := decoder.ReadToken(); err != nil {
				return err
			}
		}
		before := decoder.InputOffset()
		err := checkShapeStream(t.Elem(), decoder)
		// A shape error consumes its value. A syntax error does not, and the
		// same token would fail again without end.
		if err != nil && decoder.InputOffset() == before {
			return err
		}
		if first == nil {
			first = err
		}
	}
	if _, err := decoder.ReadToken(); err != nil {
		return err
	}
	return first
}

func checkStructStream(schema *shapeSchema, decoder *jsontext.Decoder) error {
	if _, err := decoder.ReadToken(); err != nil {
		return err
	}
	var bits uint64
	var extra []bool
	if len(schema.fields) > 64 {
		extra = make([]bool, len(schema.fields)-64)
	}
	seen := func(index int) bool {
		if index < 64 {
			return bits&(uint64(1)<<index) != 0
		}
		return extra[index-64]
	}
	firstIndex := len(schema.fields)
	var first error
	unknown := ""
	hasUnknown := false
	for decoder.PeekKind() != '}' {
		token, err := decoder.ReadToken()
		if err != nil {
			return err
		}
		name := token.String()
		index, known := schema.names[name]
		if !known {
			if !hasUnknown {
				unknown = name
				hasUnknown = true
			}
			if err := decoder.SkipValue(); err != nil {
				return err
			}
			continue
		}
		if index < 64 {
			bits |= uint64(1) << index
		} else {
			extra[index-64] = true
		}
		field := schema.fields[index]
		if err := checkShapeStream(field.kind, decoder); err != nil && index < firstIndex {
			firstIndex = index
			first = fmt.Errorf("field %q: %w", field.name, err)
		}
	}
	if _, err := decoder.ReadToken(); err != nil {
		return err
	}
	// Declaration order determines required-field and nested-field errors.
	for index, field := range schema.fields {
		if index == firstIndex {
			return first
		}
		if !seen(index) && !field.optional {
			return fmt.Errorf("missing field %q", field.name)
		}
	}
	if schema.closed && hasUnknown {
		return fmt.Errorf("unknown field %q", unknown)
	}
	return nil
}
