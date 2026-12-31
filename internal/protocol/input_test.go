package protocol

import (
	"encoding/json/v2"
	"fmt"
	"strings"
	"testing"
)

func TestIdentityBounds(t *testing.T) {
	for _, c := range []struct {
		name      string
		got, want bool
	}{
		{"session at limit", ValidDisplaySession(strings.Repeat("a", 80)), true},
		{"session over limit", ValidDisplaySession(strings.Repeat("a", 81)), false},
		{"empty session", ValidDisplaySession(""), false},
		{"non-ASCII session", ValidDisplaySession("é"), false},
		{"provider over limit", validProvider(strings.Repeat("a", 65)), false},
		{"account at limit", validAccountID(strings.Repeat("a", 128)), true},
		{"label of 80 runes", validLabel(strings.Repeat("é", 80)), true},
		{"label with slash", validLabel("a/b"), false},
	} {
		if c.got != c.want {
			t.Errorf("%s: got %v", c.name, c.got)
		}
	}
}

func TestSensitiveInputIsRedacted(t *testing.T) {
	secret := NewSensitiveInput("sk-secret")
	for _, verb := range []string{"%v", "%+v", "%#v", "%s", "%q", "%x"} {
		holder := struct{ Key SensitiveInput }{secret}
		for _, got := range []string{fmt.Sprintf(verb, secret), fmt.Sprintf(verb, holder)} {
			if !strings.Contains(got, "[REDACTED]") || strings.Contains(got, "secret") {
				t.Errorf("%s printed %q", verb, got)
			}
		}
	}
	wire, err := json.Marshal(secret)
	if err != nil || string(wire) != `"sk-secret"` {
		t.Fatalf("wire = %s, %v", wire, err)
	}
}

func TestStrictDecoding(t *testing.T) {
	valid := `{"session":"s","turn_id":"t","id":"i","text":"go"}`
	var input SteeringInput
	if err := Decode([]byte(valid), &input); err != nil || input.Validate() != nil {
		t.Fatalf("valid input: %v", err)
	}
	for name, frame := range map[string]string{
		"unknown key":   `{"session":"s","turn_id":"t","id":"i","text":"go","x":1}`,
		"key case":      `{"Session":"s","turn_id":"t","id":"i","text":"go"}`,
		"duplicate key": `{"session":"s","session":"s","turn_id":"t","id":"i","text":"go"}`,
		"missing key":   `{"session":"s","turn_id":"t","id":"i"}`,
		"null key":      `{"session":"s","turn_id":"t","id":"i","text":null}`,
	} {
		if Decode([]byte(frame), &SteeringInput{}) == nil {
			t.Errorf("%s was accepted", name)
		}
	}
}

func TestAnswerRules(t *testing.T) {
	parse := func(selections, custom string, cancel bool) error {
		var answer QuestionAnswer
		frame := fmt.Sprintf(`{"question_id":"q","session":"s","selections":%s,"custom":%s,"cancel":%v}`,
			selections, custom, cancel)
		if err := Decode([]byte(frame), &answer); err != nil {
			return err
		}
		return answer.Validate()
	}
	if err := parse("[0,7]", "null", false); err != nil {
		t.Fatal(err)
	}
	for _, bad := range []error{
		parse("[8]", "null", false), parse("[1,1]", "null", false), parse("[-1]", "null", false),
		parse("[null]", "null", false), parse("[]", `" "`, false), parse("[0]", "null", true),
	} {
		if bad == nil {
			t.Error("invalid answer was accepted")
		}
	}
}

func TestQuestionRules(t *testing.T) {
	question := Question{ID: "q", SessionID: "s", Text: "?", Options: []string{"a", "b"}}
	if err := question.Validate(); err != nil {
		t.Fatal(err)
	}
	for _, options := range [][]string{nil, {"a", "a"}, {" "}, {"a\n"}, make([]string, 9)} {
		question.Options = options
		if question.Validate() == nil {
			t.Errorf("options %q were accepted", options)
		}
	}
}
