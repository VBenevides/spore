package protocol

import (
	"bufio"
	"errors"
	"io"
)

// MaxFrameBytes is the largest request frame, with its newline.
const MaxFrameBytes = 16 * 1024 * 1024

// Frame errors.
var (
	ErrFrameTooLarge    = errors.New("protocol frame exceeds the size limit")
	ErrUnterminatedLine = errors.New("unterminated protocol frame")
)

// ReadFrame reads one newline-terminated frame. It returns io.EOF at the end of
// the stream.
func ReadFrame(reader *bufio.Reader) ([]byte, error) {
	var frame []byte
	for {
		part, err := reader.ReadSlice('\n')
		if len(frame)+len(part) > MaxFrameBytes {
			return nil, ErrFrameTooLarge
		}
		frame = append(frame, part...)
		switch {
		case err == nil:
			return frame, nil
		case errors.Is(err, bufio.ErrBufferFull):
		case errors.Is(err, io.EOF) && len(frame) > 0:
			return nil, ErrUnterminatedLine
		default:
			return nil, err
		}
	}
}
