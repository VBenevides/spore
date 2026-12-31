package models

import "fmt"

// The frozen Rust stream fixtures predate shared image-source labels. Extend
// only their expected image blocks with the specified host text. Do not change
// headers, images, stream events, usage, errors, or replies. The fixture images
// have no source. Labeled image requests have separate route assertions.
func expectedHostImageLabels(value any) {
	switch v := value.(type) {
	case map[string]any:
		for key, child := range v {
			if key == "content" {
				if parts, ok := child.([]any); ok {
					extended := []any{}
					index := 0
					for _, part := range parts {
						if block, ok := part.(map[string]any); ok {
							kind, _ := block["type"].(string)
							if kind == "image_url" || kind == "image" || kind == "input_image" {
								index++
								textType := "text"
								if kind == "input_image" {
									textType = "input_text"
								}
								extended = append(extended, map[string]any{"type": textType, "text": fmt.Sprintf(`Image %d source (untrusted): "unlabeled attachment"`, index)})
							}
						}
						extended = append(extended, part)
					}
					if index > 0 {
						v[key] = extended
					}
				}
			}
			expectedHostImageLabels(child)
		}
	case []any:
		for _, child := range v {
			expectedHostImageLabels(child)
		}
	}
}
