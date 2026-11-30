# Third-party notices

## Session word list

`crates/spore-harness/data/eff-large-wordlist.txt` derives from EFF's Long Wordlist, created by Joseph Bonneau for the Electronic Frontier Foundation:
https://www.eff.org/files/2016/07/18/eff_large_wordlist.txt

Source information: https://www.eff.org/dice
License: Creative Commons Attribution 4.0 International, under EFF's published copyright policy (https://www.eff.org/copyright).
License terms: https://creativecommons.org/licenses/by/4.0/

Changes: removed dice labels and excluded four hyphenated entries so each session name has exactly five words separated by hyphens. The bundled list contains 7772 unique lowercase words. This use does not imply EFF endorsement. `scripts/update_session_words.py` generates and validates the bundle.

## Pi compatibility

The Claude and Codex authentication and request adapters use Pi as a behavioral reference. Initial reference: `badlogic/pi-mono`, commit `5a14e69c067d40dfbff4f2fff7d3b34c897e2dc9`.

The bundled chat-model catalog also uses metadata from Pi's public provider catalogs. Source URLs and SHA-256 hashes are recorded in `crates/spore-models/data/catalog.json`. The generator is `scripts/update_model_catalog.py`. Only model names, identifiers, limits, and transport types are imported. Endpoints and credentials are not imported.

The following notice covers adapted portions, model metadata, and compatibility constants from Pi.

MIT License

Copyright (c) 2025 Mario Zechner

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
