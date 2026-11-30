from textutil import slugify

cases = {
    " Hello, World! ": "hello-world",
    "Rust  &&  Agents": "rust-agents",
    "---Already---": "already",
    "": "",
    "a_b.c": "a-b-c",
    "Ünicode 123": "nicode-123",
    "multiple---hyphens": "multiple-hyphens",
}

for value, expected in cases.items():
    actual = slugify(value)
    assert actual == expected, f"slugify({value!r}) = {actual!r}, expected {expected!r}"
print("ok")
