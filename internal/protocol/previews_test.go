package protocol

import (
	"encoding/json/jsontext"
	"encoding/json/v2"
	"testing"
)

func TestPreviewsMatchRust(t *testing.T) {
	fixtures(t, "previews.txt", func(input string) (string, error) {
		var c struct {
			Fn, Name, Output string
			Args             jsontext.Value
			Ranges           [][2]uint64
			MS, Out          uint64
			Delta            int64
		}
		if err := json.Unmarshal([]byte(input), &c, json.MatchCaseInsensitiveNames(true)); err != nil {
			t.Fatal(err)
		}
		var out any
		optional := func(text string, ok bool) {
			if ok {
				out = text
			}
		}
		switch c.Fn {
		case "tool":
			optional(ToolPreview(c.Name, c.Args))
		case "call":
			out = DelegateCall(c.Args)
		case "readable":
			optional(ReadableOutput(c.Name, c.Output))
		case "ranges":
			if ranges, ok := MatchRanges(c.Output); ok {
				pairs := [][2]uint64{}
				for _, r := range ranges {
					pairs = append(pairs, [2]uint64{r.First, r.Last})
				}
				out = pairs
			}
		case "number":
			var ranges []Range
			for _, r := range c.Ranges {
				ranges = append(ranges, Range{r[0], r[1]})
			}
			out = NumberPreview(c.Output, ranges)
		case "error":
			out = AppendErrorOutput(c.Name, c.Output)
		case "value":
			out = DisplayValue(c.Args)
		case "timer":
			out = TimerBody(c.MS, TimerTokens{c.Out, c.Delta})
		}
		data, err := Encode(out)
		return string(data), err
	})
}
