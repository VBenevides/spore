from rle import decode, encode

assert encode("aaabbc") == "a3b2c1"
assert encode("") == ""
assert encode("a") == "a1"
assert encode("aabbaa") == "a2b2a2"
assert decode("a3b2c1") == "aaabbc"
assert decode("") == ""
for text in ("a", "aabbaa", "xyz", "aaaa", "ab"):
    assert decode(encode(text)) == text, text
print("ok")
