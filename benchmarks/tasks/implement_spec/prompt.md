Implement `slugify` in `textutil.py` according to this specification:

- Lowercase the input.
- Replace every run of characters outside `a-z` and `0-9` with one hyphen.
- Trim leading and trailing hyphens.
- Return an empty string when nothing remains.

Examples:

```text
" Hello, World! " -> "hello-world"
"Rust  &&  Agents" -> "rust-agents"
"---Already---" -> "already"
"" -> ""
```

Do not change the public function name. Add no dependencies.
