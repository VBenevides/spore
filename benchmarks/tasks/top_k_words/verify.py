from words import top_words

SAMPLE = "b a b c a b"

assert top_words(SAMPLE, 2) == ["b", "a"]
assert top_words(SAMPLE, 0) == []
assert top_words(SAMPLE, -1) == []
assert top_words(SAMPLE, 10) == ["b", "a", "c"]
assert top_words("", 3) == []
assert top_words("One one TWO two three", 2) == ["one", "two"]
assert top_words("x y z", 3) == ["x", "y", "z"]
print("ok")
