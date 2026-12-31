package harness

import (
	"bufio"
	"bytes"
	"strconv"
	"strings"
	"testing"
)

// journalBytes writes count records that fill several decode batches.
func journalBytes(t *testing.T, count int) []byte {
	t.Helper()
	var out bytes.Buffer
	for i := 1; i <= count; i++ {
		line, err := encodeJournalLine(i, []byte(said("user", strconv.Itoa(i)+strings.Repeat("x", parseBatchBytes/8))))
		if err != nil {
			t.Fatal(err)
		}
		out.Write(line)
	}
	return out.Bytes()
}

func TestParseRecordsAcrossBatches(t *testing.T) {
	data := journalBytes(t, 40)
	records, durable, complete, err := parseRecords(bufio.NewReader(bytes.NewReader(data)))
	if err != nil || len(records) != 40 || durable != uint64(len(data)) || !complete {
		t.Fatal(len(records), durable, complete, err)
	}
	for i, record := range records {
		if !bytes.Contains(record, []byte(`"`+strconv.Itoa(i+1)+`x`)) {
			t.Fatal("order", i)
		}
	}
	// An unfinished last line stays out.
	records, durable, complete, err = parseRecords(bufio.NewReader(bytes.NewReader(data[:len(data)-10])))
	if err != nil || len(records) != 39 || complete || durable >= uint64(len(data)-10) {
		t.Fatal(len(records), durable, complete, err)
	}
	// A bad line in an early batch is an error, not a torn tail.
	bad := bytes.Clone(data)
	bad[bytes.IndexByte(bad, '\n')+1] = 'x'
	if _, _, _, err := parseRecords(bufio.NewReader(bytes.NewReader(bad))); err == nil {
		t.Fatal("a bad line was accepted")
	}
}

func TestContainsAt(t *testing.T) {
	for _, line := range []string{"", "k", `{"type":"context_checkpoint"}`, `kkk "type":"context_checkpoin`,
		`x "type":"context_checkpoint_reset"`, `{"type":"pi_session"}`, `_ "type":"pi_session`} {
		for _, c := range []struct {
			needle []byte
			anchor byte
		}{{checkpointType, 'k'}, {projectionType, '_'}} {
			got := containsAt([]byte(line), c.needle, bytes.IndexByte(c.needle, c.anchor))
			if got != bytes.Contains([]byte(line), c.needle) {
				t.Fatal(line, string(c.needle), got)
			}
		}
	}
}
