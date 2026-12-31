package protocol

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"reflect"
	"strings"
)

// closedType marks a struct that rejects unknown members.
type closedType interface{ closed() }

// Closed, when embedded, makes a struct reject unknown members in Decode.
type Closed struct{}

func (Closed) closed() {}

var (
	rawType    = reflect.TypeFor[jsontext.Value]()
	closedKind = reflect.TypeFor[closedType]()
)

// Decode applies the wire rules and then reads data into out. A member that is
// not a pointer must be present and not null. A `wire:"default"` member can be
// absent but not null. Names match by exact case, and duplicates fail.
func Decode(data []byte, out any) error {
	typ := reflect.TypeOf(out).Elem()
	reader := acquireShapeReader(data)
	defer releaseShapeReader(reader)
	err := checkShapeStream(typ, reader.decoder)
	if err == nil {
		// Input after the value is a syntax error too.
		if _, next := reader.decoder.ReadToken(); next != io.EOF {
			err = errors.New("invalid JSON")
		}
	}
	if err != nil {
		// Keep the established error text and input offsets on rejected shapes.
		// Valid inputs do not allocate the legacy raw-value tree.
		if !jsontext.Value(data).IsValid() {
			return errors.New("invalid JSON")
		}
		if legacy := checkShape(typ, data); legacy != nil {
			return legacy
		}
	}
	return json.Unmarshal(data, out)
}

func checkShape(t reflect.Type, data jsontext.Value) error {
	if t == rawType {
		return nil
	}
	isNull := data.Kind() == 'n'
	if t.Kind() == reflect.Pointer {
		if isNull {
			return nil
		}
		return checkShape(t.Elem(), data)
	}
	if isNull {
		return errors.New("unexpected null")
	}
	// A type with its own decoder owns its rules.
	if reflect.PointerTo(t).Implements(reflect.TypeFor[json.Unmarshaler]()) {
		return nil
	}
	switch t.Kind() {
	case reflect.Slice:
		var items []jsontext.Value
		if err := json.Unmarshal(data, &items); err != nil {
			return err
		}
		for _, item := range items {
			if err := checkShape(t.Elem(), item); err != nil {
				return err
			}
		}
	case reflect.Map:
		var members map[string]jsontext.Value
		if err := json.Unmarshal(data, &members); err != nil {
			return err
		}
		for _, value := range members {
			if err := checkShape(t.Elem(), value); err != nil {
				return err
			}
		}
	case reflect.Struct:
		var members map[string]jsontext.Value
		if err := json.Unmarshal(data, &members); err != nil {
			return err
		}
		open := false
		if err := checkFields(t, members, &open); err != nil {
			return err
		}
		if !open && t.Implements(closedKind) {
			for name := range members {
				return fmt.Errorf("unknown field %q", name)
			}
		}
	}
	return nil
}

// checkFields checks the known members and removes them from the map.
func checkFields(t reflect.Type, members map[string]jsontext.Value, open *bool) error {
	for i := range t.NumField() {
		field := t.Field(i)
		name, options, _ := strings.Cut(field.Tag.Get("json"), ",")
		if strings.Contains(options, "embed") {
			*open = true
			continue
		}
		if field.Anonymous && name == "" {
			if err := checkFields(field.Type, members, open); err != nil {
				return err
			}
			continue
		}
		if !field.IsExported() || name == "-" {
			continue
		}
		value, present := members[name]
		delete(members, name)
		if !present {
			if field.Type.Kind() == reflect.Pointer || field.Tag.Get("wire") == "default" {
				continue
			}
			return fmt.Errorf("missing field %q", name)
		}
		if err := checkShape(field.Type, value); err != nil {
			return fmt.Errorf("field %q: %w", name, err)
		}
	}
	return nil
}
