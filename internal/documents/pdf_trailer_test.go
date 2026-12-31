package documents

import (
	"fmt"
	"testing"
)

func classicPDFTrailer(prefix, dictionary string) []byte {
	return []byte(fmt.Sprintf("%sxref\n0 1\n0000000000 65535 f \ntrailer\n%s\nstartxref\n%d\n%%%%EOF\n", prefix, dictionary, len(prefix)))
}

func TestPDFEncryptionDeclarationsCannotHideInDirectValues(t *testing.T) {
	for _, value := range []string{"<< /Filter /Standard /V 99 /R 99 >>", "2 0 R", "/Standard", "42", "[1 2]"} {
		for _, key := range []string{"Encrypt", "#45ncrypt"} {
			data := classicPDFTrailer("%PDF-1.7\n", "<< /Size 1 /Root 1 0 R /"+key+" "+value+" >>")
			if !declaresPDFEncryption(data) {
				t.Error("lost encryption declaration", key, value)
			}
		}
	}
	for _, dictionary := range []string{
		"<< /Size 1 /Root 1 0 R >>",
		"<< /Size 1 /Info (trailer << /Encrypt 2 0 R >>) >>",
		"<< /Size 1 /Info << /Encrypt 2 0 R >> >>",
		"<< /Size 1 /EncryptMetadata true >>",
	} {
		if declaresPDFEncryption(classicPDFTrailer("%PDF-1.7\n", dictionary)) {
			t.Error("content or a nested key became encryption", dictionary)
		}
	}
}

func TestPDFEncryptionDeclarationsFollowXrefStreamsAndPriorRevisions(t *testing.T) {
	const prefix = "%PDF-1.7\n"
	const stream = "1 0 obj\n<< /Type /XRef /Size 1 /Encrypt << /Filter /Standard >> /Length 0 >>\nstream\n\nendstream\nendobj\n"
	data := []byte(fmt.Sprintf("%s%sstartxref\n%d\n%%%%EOF\n", prefix, stream, len(prefix)))
	if !declaresPDFEncryption(data) {
		t.Error("xref stream hid encryption")
	}
	old := string(classicPDFTrailer(prefix, "<< /Size 1 /Encrypt << /Filter /Standard >> >>"))
	latest := classicPDFTrailer(old, fmt.Sprintf("<< /Size 1 /Prev %d >>", len(prefix)))
	if !declaresPDFEncryption(latest) {
		t.Error("latest revision hid prior encryption")
	}
	for _, dictionary := range []string{"<< /Size 1 /Prev 9 >>", "<< /Size 1 /Prev -1 >>", "<< /Size 1 /Prev 999999 >>"} {
		if declaresPDFEncryption(classicPDFTrailer(prefix, dictionary)) {
			t.Error("cyclic or invalid xref reference invented encryption", dictionary)
		}
	}
}
